//! The `cli-play` action: what `amlite play recent-added --shuffle` (see `src/ctl.rs`) asks the
//! running app to do. Everything else the CLI does goes through MPRIS.

use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::{json, Value};

use amlite::cli::{DEFAULT_COUNT, MAX_COUNT, MAX_RECENT_PLAYED};
use amlite::model::TrackInfo;

use super::App;

/// How long a CLI request waits for the engine to come up (a cold start loads MusicKit).
const READY_TIMEOUT: Duration = Duration::from_secs(40);

/// Library songs, newest first. Sorted again here by `dateAdded` in case the server ignored `sort`.
fn recent_added_ids(v: &Value, n: usize) -> Vec<String> {
    let mut songs: Vec<&Value> = v["data"]
        .as_array()
        .map(|a| a.iter().filter(|r| matches!(r["type"].as_str(), Some("songs" | "library-songs"))).collect())
        .unwrap_or_default();
    // ISO-8601 timestamps sort lexicographically; the stable sort keeps the server's order on ties.
    songs.sort_by(|a, b| b["attributes"]["dateAdded"].as_str().cmp(&a["attributes"]["dateAdded"].as_str()));
    songs.into_iter().map(TrackInfo::from_resource).filter(|t| !t.id.is_empty()).map(|t| t.id).take(n).collect()
}

fn playable_ids(v: &Value, n: usize) -> Vec<String> {
    v["data"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|r| matches!(r["type"].as_str(), Some("songs" | "library-songs")))
                .map(TrackInfo::from_resource)
                .filter(|t| !t.id.is_empty())
                .map(|t| t.id)
                .take(n)
                .collect()
        })
        .unwrap_or_default()
}

/// Exact (case-insensitive) match first, then the first name containing `want`.
fn find_playlist(v: &Value, want: &str) -> Option<(String, String)> {
    let want = want.trim().to_lowercase();
    let all: Vec<(String, String)> = v["data"]
        .as_array()?
        .iter()
        .filter_map(|p| Some((p["id"].as_str()?.to_string(), p["attributes"]["name"].as_str()?.to_string())))
        .collect();
    all.iter()
        .find(|(_, n)| n.to_lowercase() == want)
        .or_else(|| all.iter().find(|(_, n)| n.to_lowercase().contains(&want)))
        .cloned()
}

impl App {
    /// Register `app.cli-play` with parameter `(source, arg, count, shuffle)` = `(ssub)`.
    pub(super) fn add_cli_action(self: &Rc<Self>, app: &adw::Application) {
        let action = gio::SimpleAction::new("cli-play", Some(glib::VariantTy::new("(ssub)").unwrap()));
        let t = self.clone();
        action.connect_activate(move |_, param| {
            let Some((source, arg, count, shuffle)) = param.and_then(|p| p.get::<(String, String, u32, bool)>()) else {
                return;
            };
            let t = t.clone();
            glib::spawn_future_local(async move { t.cli_play(&source, &arg, count, shuffle).await });
        });
        app.add_action(&action);
    }

    /// Fetch with retries until the engine answers (it may still be starting).
    async fn cli_api(self: &Rc<Self>, path: &str, params: Value) -> Result<Value, String> {
        let deadline = std::time::Instant::now() + READY_TIMEOUT;
        loop {
            if self.engine_ready.get() {
                match self.engine.api(path, params.clone()).await {
                    Ok(v) => return Ok(v),
                    Err(e) if std::time::Instant::now() >= deadline => return Err(e),
                    Err(_) => {}
                }
            } else if std::time::Instant::now() >= deadline {
                return Err("the playback engine isn't ready".into());
            }
            glib::timeout_future(Duration::from_millis(500)).await;
        }
    }

    async fn cli_play(self: &Rc<Self>, source: &str, arg: &str, count: u32, shuffle: bool) {
        let n = if count == 0 { DEFAULT_COUNT } else { count.min(MAX_COUNT) } as usize;
        let fail = |this: &Rc<Self>, msg: String| this.toast(&format!("amlite CLI: {msg}"));
        let (ids, playlist, what): (Vec<String>, Option<(String, String)>, String) = match source {
            "recent-added" => {
                let r = self.cli_api("/v1/me/library/songs", json!({"limit": n.min(100), "sort": "-dateAdded"})).await;
                match r {
                    Ok(v) => (recent_added_ids(&v, n), None, format!("your {n} most recently added songs")),
                    Err(e) => return fail(self, format!("couldn't load recently added songs: {e}")),
                }
            }
            "recent-played" => {
                let n = n.min(MAX_RECENT_PLAYED as usize);
                match self.cli_api("/v1/me/recent/played/tracks", json!({"limit": n})).await {
                    Ok(v) => (playable_ids(&v, n), None, format!("your {n} most recently played songs")),
                    Err(e) => return fail(self, format!("couldn't load recently played songs: {e}")),
                }
            }
            "playlist" => match self.cli_api("/v1/me/library/playlists", json!({"limit": 100})).await {
                Ok(v) => match find_playlist(&v, arg) {
                    Some((id, name)) => (vec![id.clone()], Some((id, name.clone())), format!("playlist \"{name}\"")),
                    None => return fail(self, format!("no library playlist named \"{arg}\"")),
                },
                Err(e) => return fail(self, format!("couldn't load playlists: {e}")),
            },
            other => return fail(self, format!("unknown source '{other}'")),
        };
        if ids.is_empty() {
            return fail(self, "nothing to play. Are you signed in?".into());
        }
        self.ui.shuffle_button.set_active(shuffle);
        let cmd = match &playlist {
            Some((id, name)) => {
                self.set_mpris_active_playlist(Some(self.playlist_entry(id, name)));
                json!({"cmd": "setQueue", "kind": "playlist", "ids": [id], "shuffle": shuffle})
            }
            None => {
                self.set_mpris_active_playlist(None);
                json!({"cmd": "setQueue", "kind": "songs", "ids": ids, "shuffle": shuffle})
            }
        };
        self.engine.send(cmd);
        self.toast(&format!("{} {what}", if shuffle { "Shuffling" } else { "Playing" }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn song(id: &str, added: &str) -> Value {
        json!({"id": id, "type": "library-songs", "attributes": {"name": id, "dateAdded": added}})
    }

    #[test]
    fn recent_added_is_newest_first_and_capped() {
        let v = json!({"data": [
            song("old", "2024-01-01T00:00:00Z"),
            song("new", "2026-01-01T00:00:00Z"),
            {"id": "mv", "type": "library-music-videos", "attributes": {"dateAdded": "2030-01-01T00:00:00Z"}},
            song("mid", "2025-01-01T00:00:00Z"),
        ]});
        assert_eq!(recent_added_ids(&v, 10), ["new", "mid", "old"]);
        assert_eq!(recent_added_ids(&v, 2), ["new", "mid"]);
        assert!(recent_added_ids(&json!({}), 5).is_empty());
    }

    #[test]
    fn playlist_lookup_prefers_exact_then_substring() {
        let v = json!({"data": [
            {"id": "p.1", "attributes": {"name": "Road Trip 2024"}},
            {"id": "p.2", "attributes": {"name": "Road Trip"}},
        ]});
        assert_eq!(find_playlist(&v, "road trip").unwrap().0, "p.2");
        assert_eq!(find_playlist(&v, "2024").unwrap().0, "p.1");
        assert!(find_playlist(&v, "nope").is_none());
    }
}
