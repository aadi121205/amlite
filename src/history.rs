//! Play/skip history (`data_dir()/history.json`) used by the recommender.
//!
//! Stored as a compact JSON array of events, newest last, capped at
//! [`MAX_EVENTS`]. Affinities are computed on the fly with exponential time decay
//! (half-life [`HALF_LIFE_DAYS`]) and squashed to `(-1, 1)` with `tanh`.
//!
//! Event weights (before decay):
//! - completed play: `+1.0`
//! - partial play (stopped/changed track without explicit skip): `+0.5 × fraction played`, min `+0.1`
//! - skip in the first 30 s: `-1.0`; later skip: `-0.4`

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::model::TrackInfo;

/// Maximum number of events kept on disk / in memory.
pub const MAX_EVENTS: usize = 5000;
/// Half-life of the affinity time decay.
pub const HALF_LIFE_DAYS: f64 = 30.0;
/// Divisor applied before `tanh` (≈ how many decayed "full plays" saturate affinity).
const AFFINITY_SCALE: f64 = 4.0;

/// Kind of history event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EventKind {
    /// Played to the end.
    #[serde(rename = "c")]
    Completed,
    /// Played partially (no explicit skip).
    #[serde(rename = "p")]
    Partial,
    /// User skipped.
    #[serde(rename = "s")]
    Skip,
}

/// One history entry (short field names keep the JSON compact).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    #[serde(rename = "i")]
    pub id: String,
    #[serde(rename = "n", default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(rename = "a", default, skip_serializing_if = "String::is_empty")]
    pub artist: String,
    #[serde(rename = "r", default, skip_serializing_if = "String::is_empty")]
    pub isrc: String,
    #[serde(rename = "g", default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    /// Unix seconds.
    #[serde(rename = "t")]
    pub time: i64,
    #[serde(rename = "k")]
    pub kind: EventKind,
    /// Seconds listened (play) or position of the skip.
    #[serde(rename = "s", default)]
    pub secs: f32,
    /// Track duration in seconds (0 if unknown).
    #[serde(rename = "d", default, skip_serializing_if = "is_zero")]
    pub dur: f32,
}

fn is_zero(v: &f32) -> bool {
    *v == 0.0
}

impl Event {
    /// Signed weight of this event before time decay.
    pub fn weight(&self) -> f64 {
        match self.kind {
            EventKind::Completed => 1.0,
            EventKind::Partial => {
                let frac = if self.dur > 0.0 { (self.secs / self.dur).clamp(0.0, 1.0) as f64 } else { 0.5 };
                (0.5 * frac).max(0.1)
            }
            EventKind::Skip => {
                if self.secs < 30.0 {
                    -1.0
                } else {
                    -0.4
                }
            }
        }
    }
}

/// Current Unix time in seconds.
pub fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// Decay factor for an event `age_secs` old: `0.5^(age / half-life)`.
pub fn decay(age_secs: i64) -> f64 {
    let days = age_secs.max(0) as f64 / 86_400.0;
    0.5f64.powf(days / HALF_LIFE_DAYS)
}

/// Normalize an artist string for comparisons: lowercase, trimmed, featured artists
/// dropped (`"A feat. B"` → `"a"`, `"A, B & C"` → `"a"`), whitespace collapsed.
/// `"Simon & Garfunkel"` stays intact (only `,` and feat-markers split).
pub fn normalize_artist(artist: &str) -> String {
    let lower = artist.to_lowercase();
    let mut cut = lower.len();
    for pat in [" feat.", " feat ", " ft.", " ft ", " featuring ", " (feat", " (with ", " with ", ","] {
        if let Some(i) = lower.find(pat) {
            cut = cut.min(i);
        }
    }
    lower[..cut].split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Play history.
#[derive(Debug, Clone, Default)]
pub struct History {
    path: Option<PathBuf>,
    events: Vec<Event>,
}

impl History {
    /// Load `data_dir()/history.json` (empty history if missing or corrupt).
    pub fn load() -> History {
        Self::load_from(&crate::config::data_dir().join("history.json"))
    }

    /// Load from an explicit path; `save()` writes back there.
    pub fn load_from(path: &Path) -> History {
        let events = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<Vec<Event>>(&b).ok())
            .unwrap_or_default();
        let mut h = History { path: Some(path.to_path_buf()), events };
        h.trim();
        h
    }

    /// History not backed by a file (`save()` is a no-op). Useful in tests.
    pub fn in_memory() -> History {
        History::default()
    }

    /// Persist (compact JSON, atomic write). No-op for in-memory histories.
    pub fn save(&self) -> io::Result<()> {
        match &self.path {
            Some(p) => crate::config::write_atomic(p, &serde_json::to_vec(&self.events)?),
            None => Ok(()),
        }
    }

    /// All events, oldest first.
    pub fn events(&self) -> &[Event] {
        &self.events
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    fn trim(&mut self) {
        if self.events.len() > MAX_EVENTS {
            let extra = self.events.len() - MAX_EVENTS;
            self.events.drain(..extra);
        }
    }

    fn event(t: &TrackInfo, kind: EventKind, secs: f64, time: i64) -> Event {
        Event {
            id: t.id.clone(),
            name: t.name.clone(),
            artist: t.artist.clone(),
            isrc: t.isrc.clone(),
            genres: t.genres.iter().filter(|g| *g != "Music").cloned().collect(),
            time,
            kind,
            secs: secs as f32,
            dur: (t.duration_ms as f64 / 1000.0) as f32,
        }
    }

    /// Append an arbitrary event (keeps the cap).
    pub fn push(&mut self, e: Event) {
        self.events.push(e);
        self.trim();
    }

    /// Record a play that ended (track finished, or user moved on without skipping).
    pub fn record_play(&mut self, t: &TrackInfo, played_secs: f64, completed: bool) {
        self.record_play_at(t, played_secs, completed, now_unix());
    }

    /// [`History::record_play`] with an explicit timestamp.
    pub fn record_play_at(&mut self, t: &TrackInfo, played_secs: f64, completed: bool, time: i64) {
        let kind = if completed { EventKind::Completed } else { EventKind::Partial };
        self.push(Self::event(t, kind, played_secs, time));
    }

    /// Record an explicit skip at `at_secs` into the track.
    pub fn record_skip(&mut self, t: &TrackInfo, at_secs: f64) {
        self.record_skip_at(t, at_secs, now_unix());
    }

    /// [`History::record_skip`] with an explicit timestamp.
    pub fn record_skip_at(&mut self, t: &TrackInfo, at_secs: f64, time: i64) {
        self.push(Self::event(t, EventKind::Skip, at_secs, time));
    }

    /// Ids of the last `n` events (plays and skips), newest first, deduplicated.
    pub fn recent_ids(&self, n: usize) -> Vec<String> {
        let mut seen = HashSet::new();
        self.events
            .iter()
            .rev()
            .take(n)
            .filter(|e| seen.insert(e.id.as_str()))
            .map(|e| e.id.clone())
            .collect()
    }

    /// The last `n` events, newest first.
    pub fn recent(&self, n: usize) -> impl Iterator<Item = &Event> {
        self.events.iter().rev().take(n)
    }

    /// Decayed, squashed artist affinity in `(-1, 1)`; 0 for unknown artists.
    pub fn artist_affinity(&self, artist: &str) -> f32 {
        self.artist_affinity_at(artist, now_unix())
    }

    /// [`History::artist_affinity`] evaluated at time `now`.
    pub fn artist_affinity_at(&self, artist: &str, now: i64) -> f32 {
        let key = normalize_artist(artist);
        if key.is_empty() {
            return 0.0;
        }
        let sum: f64 = self
            .events
            .iter()
            .filter(|e| normalize_artist(&e.artist) == key)
            .map(|e| e.weight() * decay(now - e.time))
            .sum();
        (sum / AFFINITY_SCALE).tanh() as f32
    }

    /// Decayed, squashed genre affinity in `(-1, 1)` (genre names compared case-insensitively).
    pub fn genre_affinity(&self, genre: &str) -> f32 {
        self.genre_affinity_at(genre, now_unix())
    }

    /// [`History::genre_affinity`] evaluated at time `now`.
    pub fn genre_affinity_at(&self, genre: &str, now: i64) -> f32 {
        let g = genre.to_lowercase();
        let sum: f64 = self
            .events
            .iter()
            .filter(|e| e.genres.iter().any(|x| x.to_lowercase() == g))
            .map(|e| e.weight() * decay(now - e.time))
            .sum();
        // Genres accumulate far more events than artists; scale accordingly.
        (sum / (AFFINITY_SCALE * 4.0)).tanh() as f32
    }

    /// Whether any event (play or skip) involves this artist.
    pub fn knows_artist(&self, artist: &str) -> bool {
        let key = normalize_artist(artist);
        !key.is_empty() && self.events.iter().any(|e| normalize_artist(&e.artist) == key)
    }

    /// Number of skips of `artist` among the last `window` events.
    pub fn recent_skips(&self, artist: &str, window: usize) -> usize {
        let key = normalize_artist(artist);
        self.recent(window)
            .filter(|e| e.kind == EventKind::Skip && normalize_artist(&e.artist) == key)
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: &str, artist: &str, genres: &[&str]) -> TrackInfo {
        TrackInfo {
            id: id.into(),
            name: format!("Song {id}"),
            artist: artist.into(),
            duration_ms: 200_000,
            genres: genres.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 86_400;

    #[test]
    fn normalize() {
        assert_eq!(normalize_artist("  Daft  Punk "), "daft punk");
        assert_eq!(normalize_artist("Drake feat. Rihanna"), "drake");
        assert_eq!(normalize_artist("Calvin Harris, Dua Lipa"), "calvin harris");
        assert_eq!(normalize_artist("Simon & Garfunkel"), "simon & garfunkel");
        assert_eq!(normalize_artist("A ft. B"), "a");
        assert_eq!(normalize_artist("SZA (feat. X)"), "sza");
    }

    #[test]
    fn decay_half_life() {
        assert!((decay(0) - 1.0).abs() < 1e-9);
        assert!((decay(30 * DAY) - 0.5).abs() < 1e-9);
        assert!((decay(60 * DAY) - 0.25).abs() < 1e-9);
        assert_eq!(decay(-5), 1.0);
    }

    #[test]
    fn affinity_signs_and_decay() {
        let mut h = History::in_memory();
        assert_eq!(h.artist_affinity_at("X", NOW), 0.0);
        for i in 0..3 {
            h.record_play_at(&track(&i.to_string(), "Liked", &["Pop", "Music"]), 200.0, true, NOW);
        }
        h.record_skip_at(&track("9", "Hated", &["Metal"]), 5.0, NOW);
        let liked = h.artist_affinity_at("liked", NOW);
        assert!(liked > 0.5 && liked < 1.0, "{liked}");
        assert!(h.artist_affinity_at("Hated", NOW) < -0.2);
        // Same events 90 days later are worth 1/8.
        let later = h.artist_affinity_at("Liked", NOW + 90 * DAY);
        assert!(later > 0.0 && later < liked / 4.0, "{later}");
        assert!(h.genre_affinity_at("pop", NOW) > 0.0);
        assert!(h.genre_affinity_at("Metal", NOW) < 0.0);
        // "Music" is filtered from stored genres.
        assert_eq!(h.genre_affinity_at("Music", NOW), 0.0);
        // Featured credit counts for the main artist.
        assert!(h.artist_affinity_at("Liked feat. Someone", NOW) > 0.5);
    }

    #[test]
    fn skip_weights() {
        let mut h = History::in_memory();
        h.record_skip_at(&track("1", "A", &[]), 3.0, NOW);
        h.record_skip_at(&track("2", "B", &[]), 120.0, NOW);
        assert!(h.artist_affinity_at("A", NOW) < h.artist_affinity_at("B", NOW));
        assert_eq!(h.recent_skips("a", 10), 1);
        assert!(h.knows_artist("B") && !h.knows_artist("C"));
    }

    #[test]
    fn partial_play_weight() {
        let mut e = History::event(&track("1", "A", &[]), EventKind::Partial, 100.0, NOW);
        assert!((e.weight() - 0.25).abs() < 1e-6);
        e.secs = 1.0;
        assert!((e.weight() - 0.1).abs() < 1e-6);
    }

    #[test]
    fn recent_ids_order_and_dedupe() {
        let mut h = History::in_memory();
        for id in ["a", "b", "c", "b", "d"] {
            h.record_play_at(&track(id, "X", &[]), 10.0, true, NOW);
        }
        assert_eq!(h.recent_ids(10), vec!["d", "b", "c", "a"]);
        assert_eq!(h.recent_ids(2), vec!["d", "b"]);
    }

    #[test]
    fn cap() {
        let mut h = History::in_memory();
        for i in 0..MAX_EVENTS + 10 {
            h.record_play_at(&track(&i.to_string(), "X", &[]), 1.0, false, NOW);
        }
        assert_eq!(h.len(), MAX_EVENTS);
        assert_eq!(h.events()[0].id, "10");
    }

    #[test]
    fn save_load_roundtrip_compact() {
        let dir = std::env::temp_dir().join(format!("amlite-hist-{}", std::process::id()));
        let path = dir.join("history.json");
        let mut h = History::load_from(&path);
        assert!(h.is_empty());
        h.record_play_at(&track("1", "A", &["Rock", "Music"]), 200.0, true, NOW);
        h.record_skip_at(&track("2", "B", &[]), 4.0, NOW + 1);
        h.save().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("[{\"i\":\"1\""), "{text}");
        assert!(!text.contains('\n'));
        let h2 = History::load_from(&path);
        assert_eq!(h2.events(), h.events());
        std::fs::write(&path, "garbage").unwrap();
        assert!(History::load_from(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
