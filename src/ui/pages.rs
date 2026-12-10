//! For You (rows like Apple Music's Home) and Radio.

use std::collections::HashSet;
use std::rc::Rc;

use gtk::glib;
use serde_json::{json, Value};

use super::App;

impl App {
    /// For You: On Repeat (heavy rotation), Recently Played, then one row per Apple
    /// recommendation group (Made for You mixes, …).
    pub(super) fn open_for_you(self: &Rc<Self>) {
        let page = self.reset_browse("For You");
        let this = self.clone();
        glib::spawn_future_local(async move {
            let mut any = false;
            let mut seen = HashSet::new();
            let mut dedup = |items: Vec<Value>| -> Vec<Value> {
                items.into_iter().filter(|r| seen.insert(r["id"].as_str().unwrap_or("").to_string())).collect()
            };
            let rec = this.engine.api("/v1/me/recommendations", json!({"limit": 10})).await;
            if this.page_gen.get() != page {
                return;
            }
            let groups: Vec<Value> = match &rec {
                Ok(v) => v["data"].as_array().cloned().unwrap_or_default(),
                Err(e) => {
                    this.toast(&format!("Couldn't load recommendations: {e}"));
                    Vec::new()
                }
            };
            // "Made for You" (personal mixes) first, like Apple Music.
            let mut rest = Vec::new();
            for g in groups {
                let title = g.pointer("/attributes/title/stringForDisplay").and_then(Value::as_str).unwrap_or("").to_string();
                let items = g.pointer("/relationships/contents/data").and_then(Value::as_array).cloned().unwrap_or_default();
                if title.to_lowercase().contains("made for you") {
                    let items = dedup(items);
                    any |= !items.is_empty();
                    this.browse_cards(&title, &items);
                } else {
                    rest.push((title, items));
                }
            }
            let heavy = this.engine.api("/v1/me/history/heavy-rotation", json!({"limit": 15})).await;
            if this.page_gen.get() != page {
                return;
            }
            if let Ok(v) = heavy {
                let items = dedup(v["data"].as_array().cloned().unwrap_or_default());
                any |= !items.is_empty();
                this.browse_cards("On Repeat", &items);
            }
            let recent = this.engine.api("/v1/me/recent/played", json!({"limit": 15})).await;
            if this.page_gen.get() != page {
                return;
            }
            if let Ok(v) = recent {
                let items = dedup(v["data"].as_array().cloned().unwrap_or_default());
                any |= !items.is_empty();
                this.browse_cards("Recently Played", &items);
            }
            for (title, items) in rest {
                let items = dedup(items);
                any |= !items.is_empty();
                this.browse_cards(if title.is_empty() { "Recommended" } else { &title }, &items);
            }
            if !any {
                this.browse_failed("No recommendations yet: play some music first");
            }
        });
    }

    /// Radio: live stations, your personal station, and stations per genre.
    pub(super) fn open_radio(self: &Rc<Self>) {
        let page = self.reset_browse("Radio");
        let this = self.clone();
        glib::spawn_future_local(async move {
            let stations = |v: &Value| v["data"].as_array().cloned().unwrap_or_default();
            let live = this
                .engine
                .api("/v1/catalog/{{storefrontId}}/stations", json!({"filter[featured]": "apple-music-live-radio"}))
                .await;
            if this.page_gen.get() != page {
                return;
            }
            match &live {
                Ok(v) => this.browse_cards("Live Radio", &stations(v)),
                Err(e) => return this.browse_failed(&format!("Couldn't load radio: {e}")),
            }
            if let Ok(v) = this.engine.api("/v1/catalog/{{storefrontId}}/stations", json!({"filter[identity]": "personal"})).await {
                if this.page_gen.get() != page {
                    return;
                }
                this.browse_cards("Your Station", &stations(&v));
            }
            let genres = this.engine.api("/v1/catalog/{{storefrontId}}/station-genres", json!({"limit": 30})).await;
            if this.page_gen.get() != page {
                return;
            }
            let genres: Vec<(String, String)> = genres
                .ok()
                .and_then(|v| v["data"].as_array().cloned())
                .unwrap_or_default()
                .iter()
                .filter_map(|g| Some((g["id"].as_str()?.to_string(), g.pointer("/attributes/name")?.as_str()?.to_string())))
                .take(12)
                .collect();
            for (id, name) in genres {
                let res = this
                    .engine
                    .api(&format!("/v1/catalog/{{{{storefrontId}}}}/station-genres/{id}/stations"), json!({"limit": 15}))
                    .await;
                if this.page_gen.get() != page {
                    return;
                }
                if let Ok(v) = res {
                    this.browse_cards(&name, &stations(&v));
                }
            }
        });
    }
}
