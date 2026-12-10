//! Live synced lyric line → GNOME "Dynamic Music Pill" (and anything else that owns
//! `org.gnome.Shell.TrayLyric`).
//!
//! The extension exports `org.gnome.Shell.TrayLyric.UpdateLyric(s json)` at
//! `/org/gnome/Shell/TrayLyric` with JSON `{content, time, sender, words?, positionMs?}`.
//! `sender` must be a substring of the active MPRIS player's bus name, so we send
//! `"amlite"`; an empty `content` clears the line.
//!
//! The name is watched with `g_bus_watch_name` (no polling, no errors when the
//! extension is absent; it re-appears after an extension reload and we resend).
//! All calls are fire-and-forget on the glib main loop.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::gio;
use gtk::prelude::*;
use serde_json::{Value, json};

use crate::lyrics::Lyrics;

pub const BUS_NAME: &str = "org.gnome.Shell.TrayLyric";
pub const OBJECT_PATH: &str = "/org/gnome/Shell/TrayLyric";
pub const INTERFACE: &str = "org.gnome.Shell.TrayLyric";
/// Must be a substring of our MPRIS bus name (`org.mpris.MediaPlayer2.amlite`).
pub const SENDER: &str = crate::mpris::BUS_SUFFIX;
/// Shown during instrumental gaps between lines, so the pill doesn't fall back
/// to its own lyric source mid-song.
pub const GAP_TEXT: &str = "♪";
/// Minimum interval between `positionMs` refreshes of a word-timed line (≤ ~4 Hz
/// with the engine's ~4 Hz `time` events).
pub const POSITION_INTERVAL: Duration = Duration::from_millis(200);

/// What the pill should show at a given position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Nothing (no synced lyrics, before the first line, after the last one).
    Nothing,
    /// Line index into `Lyrics::lines`.
    Line(usize),
    /// Instrumental gap between two lines; the index is the line before the gap.
    Gap(usize),
}

/// Decide what to show at `pos_ms`.
pub fn target(lyrics: Option<&Lyrics>, pos_ms: u64) -> Target {
    let Some(l) = lyrics.filter(|l| l.synced && !l.lines.is_empty()) else { return Target::Nothing };
    if let Some(i) = l.line_at(pos_ms)
        && !l.lines[i].text.trim().is_empty()
    {
        return Target::Line(i);
    }
    match l.line_at_or_before(pos_ms) {
        Some(i) if i + 1 < l.lines.len() => Target::Gap(i),
        _ => Target::Nothing,
    }
}

/// JSON payload for `UpdateLyric` (`None` position omits `positionMs`).
pub fn payload(lyrics: Option<&Lyrics>, t: Target, pos_ms: Option<u64>) -> Value {
    let (content, time, words) = match (t, lyrics) {
        (Target::Line(i), Some(l)) => {
            let line = &l.lines[i];
            let words: Vec<Value> = line
                .words
                .iter()
                .filter(|w| !w.text.trim().is_empty())
                .map(|w| {
                    json!({
                        "text": w.text.trim(),
                        "time": w.start_ms,
                        "hasSpace": w.text.ends_with(char::is_whitespace),
                    })
                })
                .collect();
            (line.text.trim().to_string(), line.start_ms, words)
        }
        (Target::Gap(i), Some(l)) => {
            let prev = &l.lines[i];
            (GAP_TEXT.to_string(), prev.end_ms.max(prev.start_ms), Vec::new())
        }
        _ => (String::new(), 0, Vec::new()),
    };
    let mut v = json!({"content": content, "time": time, "sender": SENDER});
    if !words.is_empty() {
        v["words"] = Value::Array(words);
        if let Some(p) = pos_ms {
            v["positionMs"] = json!(p);
        }
    }
    v
}

#[derive(Default)]
struct State {
    /// Connection while the name has an owner.
    conn: Option<gio::DBusConnection>,
    /// What the current owner was last told; `None` = nothing sent to this owner yet.
    shown: Option<Target>,
    last_send: Option<Instant>,
}

/// Client for `org.gnome.Shell.TrayLyric`. Create on the GTK thread.
pub struct TrayLyric {
    state: Rc<RefCell<State>>,
    watch: Option<gio::WatcherId>,
}

impl std::fmt::Debug for TrayLyric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrayLyric").field("present", &self.present()).finish()
    }
}

impl Default for TrayLyric {
    fn default() -> Self {
        Self::new()
    }
}

impl TrayLyric {
    /// Watch `org.gnome.Shell.TrayLyric` on the session bus.
    pub fn new() -> Self {
        let state: Rc<RefCell<State>> = Rc::default();
        let (s1, s2) = (state.clone(), state.clone());
        let watch = gio::bus_watch_name(
            gio::BusType::Session,
            BUS_NAME,
            gio::BusNameWatcherFlags::NONE,
            move |conn, _, _| {
                let mut s = s1.borrow_mut();
                s.conn = Some(conn);
                s.shown = None;
            },
            move |_, _| {
                let mut s = s2.borrow_mut();
                s.conn = None;
                s.shown = None;
            },
        );
        TrayLyric { state, watch: Some(watch) }
    }

    /// Whether the TrayLyric service is currently on the bus.
    pub fn present(&self) -> bool {
        self.state.borrow().conn.is_some()
    }

    fn send(&self, msg: &Value) {
        let mut s = self.state.borrow_mut();
        let Some(conn) = s.conn.clone() else { return };
        s.last_send = Some(Instant::now());
        drop(s);
        conn.call(
            Some(BUS_NAME),
            OBJECT_PATH,
            INTERFACE,
            "UpdateLyric",
            Some(&(msg.to_string(),).to_variant()),
            None,
            gio::DBusCallFlags::NO_AUTO_START,
            2000,
            None::<&gio::Cancellable>,
            |_| {},
        );
    }

    /// Call on every position update. Sends when the line changes; refreshes
    /// `positionMs` (≤ ~4 Hz) while a word-timed line is active. Nothing is sent
    /// while not playing (so a paused amlite doesn't fight another player).
    pub fn update(&self, lyrics: Option<&Lyrics>, pos_ms: u64, playing: bool) {
        if !playing {
            return;
        }
        let (shown, last_send) = {
            let s = self.state.borrow();
            if s.conn.is_none() {
                return;
            }
            (s.shown, s.last_send)
        };
        let t = target(lyrics, pos_ms);
        if shown == Some(t) {
            // Same line: only word-timed lines need position refreshes.
            let Target::Line(i) = t else { return };
            let Some(line) = lyrics.and_then(|l| l.lines.get(i)) else { return };
            let last_word = line.words.iter().map(|w| w.start_ms).max();
            let due = last_send.is_none_or(|ts| ts.elapsed() >= POSITION_INTERVAL);
            // Stop once the last word is highlighted (one extra refresh covers it).
            if due && last_word.is_some_and(|lw| pos_ms <= lw + POSITION_INTERVAL.as_millis() as u64) {
                self.send(&payload(lyrics, t, Some(pos_ms)));
            }
            return;
        }
        self.state.borrow_mut().shown = Some(t);
        if t == Target::Nothing && matches!(shown, None | Some(Target::Nothing)) {
            return; // nothing on screen to clear
        }
        self.send(&payload(lyrics, t, Some(pos_ms)));
    }

    /// Clear the line (track change, stop). Only sends if we showed something.
    pub fn clear(&self) {
        let shown = {
            let mut s = self.state.borrow_mut();
            if s.conn.is_none() {
                return;
            }
            s.shown.replace(Target::Nothing)
        };
        if matches!(shown, Some(Target::Line(_) | Target::Gap(_))) {
            self.send(&payload(None, Target::Nothing, None));
        }
    }
}

impl TrayLyric {
    /// [`TrayLyric::clear`] and block until it is written (for app shutdown).
    pub fn clear_sync(&self) {
        self.clear();
        let conn = self.state.borrow().conn.clone();
        if let Some(conn) = conn {
            let _ = conn.flush_sync(None::<&gio::Cancellable>);
        }
    }
}

impl Drop for TrayLyric {
    fn drop(&mut self) {
        // Leave nothing stale on the panel (best effort: queued on the connection).
        self.clear_sync();
        if let Some(w) = self.watch.take() {
            gio::bus_unwatch_name(w);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lyrics::{Line, Word};

    fn lyr() -> Lyrics {
        let line = |s, e, t: &str| Line { start_ms: s, end_ms: e, text: t.into(), ..Default::default() };
        let mut l = Lyrics {
            synced: true,
            lines: vec![line(1000, 3000, "one"), line(3000, 5000, "two"), line(20000, 22000, "three")],
        };
        l.lines[1].words = vec![
            Word { start_ms: 3000, end_ms: 3500, text: "two ".into() },
            Word { start_ms: 3500, end_ms: 4000, text: "words".into() },
        ];
        l
    }

    #[test]
    fn targets() {
        let l = lyr();
        assert_eq!(target(Some(&l), 0), Target::Nothing);
        assert_eq!(target(Some(&l), 1500), Target::Line(0));
        assert_eq!(target(Some(&l), 3200), Target::Line(1));
        assert_eq!(target(Some(&l), 6000), Target::Line(1)); // grace period
        assert_eq!(target(Some(&l), 9000), Target::Gap(1));
        assert_eq!(target(Some(&l), 21000), Target::Line(2));
        assert_eq!(target(Some(&l), 60000), Target::Nothing);
        assert_eq!(target(None, 1500), Target::Nothing);
        let unsynced = Lyrics { synced: false, ..l };
        assert_eq!(target(Some(&unsynced), 1500), Target::Nothing);
    }

    #[test]
    fn payloads() {
        let l = lyr();
        let p = payload(Some(&l), Target::Line(0), Some(1500));
        assert_eq!(p, json!({"content": "one", "time": 1000, "sender": "amlite"}));
        let p = payload(Some(&l), Target::Line(1), Some(3600));
        assert_eq!(
            p,
            json!({"content": "two", "time": 3000, "sender": "amlite", "positionMs": 3600, "words": [
                {"text": "two", "time": 3000, "hasSpace": true},
                {"text": "words", "time": 3500, "hasSpace": false},
            ]})
        );
        assert_eq!(payload(Some(&l), Target::Gap(1), None)["content"], "♪");
        assert_eq!(payload(None, Target::Nothing, None), json!({"content": "", "time": 0, "sender": "amlite"}));
    }
}
