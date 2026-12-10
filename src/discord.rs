//! Discord Rich Presence ("Listening to …").
//!
//! [`Discord::set`] can be called as often as the engine reports time (≈4 Hz): it
//! only talks to Discord when the track, play state, or timeline actually changes
//! (seek > 2 s), which keeps us well under Discord's 5-updates/20-s rate limit.
//! Connection is lazy and errors are swallowed; when Discord isn't running we retry
//! at most every [`RECONNECT_INTERVAL`]. Nothing here panics.
//!
//! The IPC calls are blocking socket writes (fast, local). Calling from the GTK
//! thread is acceptable, but a worker thread is nicer.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use discord_rich_presence::activity::{Activity, ActivityType, Assets, Button, StatusDisplayType, Timestamps};
use discord_rich_presence::{DiscordIpc, DiscordIpcClient};

use crate::model::TrackInfo;

/// Minimum time between connection attempts while Discord is unavailable.
pub const RECONNECT_INTERVAL: Duration = Duration::from_secs(15);
/// Timeline drift (ms) that counts as a seek and triggers an update.
const DRIFT_MS: i64 = 2000;

/// What we last sent, to suppress redundant updates.
#[derive(Debug, Clone, PartialEq)]
struct Sent {
    id: String,
    playing: bool,
    start_ms: i64,
}

/// Discord presence client.
pub struct Discord {
    client_id: String,
    client: Option<DiscordIpcClient>,
    last_attempt: Option<Instant>,
    sent: Option<Sent>,
}

impl std::fmt::Debug for Discord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Discord")
            .field("client_id", &self.client_id)
            .field("connected", &self.client.is_some())
            .finish()
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Discord requires 2..=128 chars for text fields.
pub fn fit_text(s: &str) -> String {
    let mut t: String = s.trim().chars().take(128).collect();
    if t.is_empty() {
        t = "Unknown".into();
    }
    while t.chars().count() < 2 {
        t.push(' ');
        t.push('\u{200b}');
    }
    if t.chars().count() > 128 {
        t = t.chars().take(128).collect();
    }
    t
}

/// Apple Music web link for a catalog song id (library ids → `None`).
pub fn song_url(id: &str) -> Option<String> {
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())).then(|| format!("https://music.apple.com/song/{id}"))
}

/// The presence fields derived from a track; separated out for testing.
#[derive(Debug, Clone, PartialEq)]
pub struct Presence {
    pub details: String,
    pub state: String,
    pub large_image: Option<String>,
    pub large_text: Option<String>,
    /// Unix ms (start, end) when playing.
    pub timestamps: Option<(i64, i64)>,
    pub button_url: Option<String>,
}

impl Presence {
    /// Build presence for `t` at `position_s`, evaluated at wall-clock `now_ms`.
    pub fn build(t: &TrackInfo, position_s: f64, playing: bool, now_ms: i64) -> Presence {
        let large_image = (!t.artwork_url.is_empty()).then(|| t.artwork(512)).filter(|u| u.starts_with("http"));
        let start = now_ms - (position_s.max(0.0) * 1000.0) as i64;
        let timestamps = (playing && t.duration_ms > 0).then(|| (start, start + t.duration_ms as i64));
        Presence {
            details: fit_text(&t.name),
            state: fit_text(&t.artist),
            large_text: (!t.album.is_empty()).then(|| fit_text(&t.album)),
            large_image,
            timestamps,
            button_url: song_url(&t.id),
        }
    }

    fn activity(&self) -> Activity<'_> {
        let mut assets = Assets::new();
        if let Some(img) = &self.large_image {
            assets = assets.large_image(img.as_str());
        }
        if let Some(txt) = &self.large_text {
            assets = assets.large_text(txt.as_str());
        }
        let mut a = Activity::new()
            .activity_type(ActivityType::Listening)
            .status_display_type(StatusDisplayType::Details)
            .details(self.details.as_str())
            .state(self.state.as_str())
            .assets(assets);
        if let Some((s, e)) = self.timestamps {
            a = a.timestamps(Timestamps::new().start(s).end(e));
        }
        if let Some(url) = &self.button_url {
            a = a.buttons(vec![Button::new("Listen on Apple Music", url.as_str())]);
        }
        a
    }
}

impl Discord {
    /// Create a client for your Discord application id. Doesn't connect yet.
    /// An empty `client_id` makes every call a no-op.
    pub fn new(client_id: &str) -> Discord {
        Discord { client_id: client_id.trim().to_string(), client: None, last_attempt: None, sent: None }
    }

    pub fn is_connected(&self) -> bool {
        self.client.is_some()
    }

    fn ensure_client(&mut self) -> bool {
        if self.client.is_some() {
            return true;
        }
        if self.client_id.is_empty() || self.last_attempt.is_some_and(|t| t.elapsed() < RECONNECT_INTERVAL) {
            return false;
        }
        self.last_attempt = Some(Instant::now());
        let mut c = DiscordIpcClient::new(&self.client_id);
        if c.connect().is_ok() {
            self.client = Some(c);
            self.sent = None;
            true
        } else {
            false
        }
    }

    fn drop_client(&mut self) {
        if let Some(mut c) = self.client.take() {
            let _ = c.close();
        }
        self.sent = None;
        self.last_attempt = Some(Instant::now());
    }

    /// Whether an update is needed given what was last sent.
    fn needs_update(&self, id: &str, playing: bool, start_ms: i64) -> bool {
        match &self.sent {
            None => true,
            Some(s) => s.id != id || s.playing != playing || (playing && (s.start_ms - start_ms).abs() > DRIFT_MS),
        }
    }

    /// Show `t` as the current activity. `position_s` = playback position in seconds.
    pub fn set(&mut self, t: &TrackInfo, position_s: f64, playing: bool) {
        let now = now_ms();
        let start = now - (position_s.max(0.0) * 1000.0) as i64;
        if !self.needs_update(&t.id, playing, start) || !self.ensure_client() {
            return;
        }
        let p = Presence::build(t, position_s, playing, now);
        let ok = match self.client.as_mut() {
            Some(c) => c.set_activity(p.activity()).is_ok(),
            None => false,
        };
        if ok {
            self.sent = Some(Sent { id: t.id.clone(), playing, start_ms: start });
        } else {
            self.drop_client();
        }
    }

    /// Clear the activity (e.g. on stop). Doesn't reconnect just to clear.
    pub fn clear(&mut self) {
        if let Some(c) = self.client.as_mut() {
            if c.clear_activity().is_err() {
                self.drop_client();
                return;
            }
        }
        self.sent = None;
    }
}

impl Drop for Discord {
    fn drop(&mut self) {
        if let Some(mut c) = self.client.take() {
            let _ = c.clear_activity();
            let _ = c.close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track() -> TrackInfo {
        TrackInfo {
            id: "1440818588".into(),
            name: "Song".into(),
            artist: "A".into(),
            album: "Album".into(),
            artwork_url: "https://is1-ssl.mzstatic.com/image/{w}x{h}bb.{f}".into(),
            duration_ms: 200_000,
            ..Default::default()
        }
    }

    #[test]
    fn presence_fields() {
        let p = Presence::build(&track(), 50.0, true, 1_000_000);
        assert_eq!(p.details, "Song");
        assert_eq!(p.state, "A\u{0020}\u{200b}");
        assert_eq!(p.large_image.as_deref(), Some("https://is1-ssl.mzstatic.com/image/512x512bb.jpg"));
        assert_eq!(p.timestamps, Some((950_000, 1_150_000)));
        assert_eq!(p.button_url.as_deref(), Some("https://music.apple.com/song/1440818588"));
        let paused = Presence::build(&track(), 50.0, false, 1_000_000);
        assert_eq!(paused.timestamps, None);
        let lib = Presence::build(&TrackInfo { id: "i.abc".into(), artwork_url: "/local/{w}".into(), ..track() }, 0.0, true, 0);
        assert_eq!(lib.button_url, None);
        assert_eq!(lib.large_image, None);
        // Building the activity must serialize fine.
        let _ = serde_json::to_string(&p.activity()).unwrap();
    }

    #[test]
    fn text_limits() {
        assert_eq!(fit_text(""), "Unknown");
        assert_eq!(fit_text(&"x".repeat(300)).chars().count(), 128);
        assert!(fit_text("y").chars().count() >= 2);
    }

    #[test]
    fn no_discord_no_panic() {
        // Empty client id: everything is a no-op.
        let mut d = Discord::new("");
        d.set(&track(), 1.0, true);
        d.clear();
        assert!(!d.is_connected());
        // Bogus client id with (almost certainly) no usable Discord: must not panic,
        // and must not retry the connection on every call.
        let mut d = Discord::new("123");
        d.set(&track(), 1.0, true);
        let first = d.last_attempt;
        d.set(&TrackInfo { id: "2".into(), ..track() }, 1.0, true);
        if !d.is_connected() {
            assert_eq!(d.last_attempt, first);
        }
        d.clear();
    }

    #[test]
    fn update_suppression() {
        let mut d = Discord::new("");
        assert!(d.needs_update("1", true, 0));
        d.sent = Some(Sent { id: "1".into(), playing: true, start_ms: 10_000 });
        assert!(!d.needs_update("1", true, 11_000));
        assert!(d.needs_update("1", true, 13_000), "seek");
        assert!(d.needs_update("1", false, 10_000), "pause");
        assert!(d.needs_update("2", true, 10_000), "track change");
        d.sent = Some(Sent { id: "1".into(), playing: false, start_ms: 0 });
        assert!(!d.needs_update("1", false, 99_999), "paused position changes don't matter");
    }
}
