//! MPRIS (`org.mpris.MediaPlayer2.amlite`) on the glib main loop.
//!
//! Built on `mpris_server::Player` (a `!Send`, `Rc`-based server). All D-Bus traffic is
//! driven by futures spawned with `spawn_local` on the glib `MainContext` that was the
//! thread-default when [`Mpris::start`] was called, so create it on the GTK thread:
//!
//! ```ignore
//! let (tx, rx) = async_channel::unbounded::<amlite::mpris::MprisCmd>();
//! glib::spawn_future_local(async move {
//!     match amlite::mpris::Mpris::start(tx).await {
//!         Ok(mpris) => { /* store it, e.g. in an Rc<RefCell<Option<Mpris>>> */ }
//!         Err(e) => eprintln!("MPRIS unavailable: {e}"),
//!     }
//! });
//! glib::spawn_future_local(async move {
//!     while let Ok(cmd) = rx.recv().await { /* map to engine commands */ }
//! });
//! ```
//!
//! Setters are synchronous; they update local state immediately and emit
//! `PropertiesChanged` asynchronously (only when a value actually changed).
//! The track's full plain lyrics go into `xesam:asText` (GNOME "Dynamic Music Pill" reads it
//! as the whole lyrics text); the live line is pushed separately, see [`crate::traylyric`].
//! Every state change is applied in order by one task, and a track change emits
//! `Metadata` followed by `Seeked(0)`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;
use mpris_server::{LoopStatus, Metadata, PlaybackStatus, Player, Time, TrackId};

use crate::model::TrackInfo;

/// Bus name suffix: `org.mpris.MediaPlayer2.amlite`.
pub const BUS_SUFFIX: &str = "amlite";
/// Artwork size used for `mpris:artUrl`.
pub const ART_SIZE: u32 = 600;

/// A command received over MPRIS, to be forwarded to the engine.
#[derive(Debug, Clone, PartialEq)]
pub enum MprisCmd {
    Play,
    Pause,
    PlayPause,
    Stop,
    Next,
    Previous,
    /// Relative seek in microseconds (may be negative).
    Seek(i64),
    /// Absolute position in microseconds (only sent when the track id matches the current track).
    SetPosition(i64),
    /// 0.0..=1.0 (clamped).
    Volume(f64),
    SetShuffle(bool),
    /// Engine repeat mode: 0 none, 1 one (Track), 2 all (Playlist).
    SetRepeat(u8),
    Raise,
    Quit,
}

/// Object path used as `mpris:trackid` for an Apple Music id:
/// `/org/amlite/track/<id>` with every char outside `[A-Za-z0-9_]` replaced by `_`.
/// An empty id maps to `/org/mpris/MediaPlayer2/TrackList/NoTrack`.
pub fn track_object_path(id: &str) -> String {
    if id.is_empty() {
        return "/org/mpris/MediaPlayer2/TrackList/NoTrack".into();
    }
    let s: String = id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect();
    format!("/org/amlite/track/{s}")
}

fn track_id(id: &str) -> TrackId {
    TrackId::try_from(track_object_path(id)).unwrap_or(TrackId::NO_TRACK)
}

/// Build the MPRIS metadata map for a track (+ optional full plain lyrics for `xesam:asText`).
pub fn build_metadata(t: &TrackInfo, lyrics: Option<&str>) -> Metadata {
    let mut m = Metadata::new();
    m.set_trackid(Some(track_id(&t.id)));
    if !t.name.is_empty() {
        m.set_title(Some(t.name.clone()));
    }
    if !t.artist.is_empty() {
        m.set_artist(Some([t.artist.clone()]));
    }
    if !t.album.is_empty() {
        m.set_album(Some(t.album.clone()));
    }
    if t.duration_ms > 0 {
        m.set_length(Some(Time::from_millis(t.duration_ms as i64)));
    }
    if !t.artwork_url.is_empty() {
        m.set_art_url(Some(t.artwork(ART_SIZE)));
    }
    if let Some(u) = crate::discord::song_url(&t.id) {
        m.set_url(Some(u));
    }
    let genres: Vec<String> = t.genres.iter().filter(|g| *g != "Music").cloned().collect();
    if !genres.is_empty() {
        m.set_genre(Some(genres));
    }
    if let Some(l) = lyrics.map(str::trim).filter(|l| !l.is_empty()) {
        m.set_lyrics(Some(l.to_string()));
    }
    m
}

/// A state change, applied in order by a single task so clients see e.g.
/// `Metadata` → `Seeked(0)` → `PlaybackStatus` in the order they were made.
enum Op {
    Metadata(Metadata),
    Status(PlaybackStatus),
    Seeked(Time),
    Volume(f64),
    Shuffle(bool),
    Loop(LoopStatus),
    CanNext(bool),
    CanPrev(bool),
}

/// Position jumps larger than this (µs) between two updates emit `Seeked`.
pub const JUMP_US: i64 = 2_000_000;

/// Running MPRIS server. Dropping it (or [`Mpris::shutdown`]) releases the bus name.
pub struct Mpris {
    player: Rc<Player>,
    ops: async_channel::Sender<Op>,
    track: Rc<RefCell<Option<TrackInfo>>>,
    /// Full plain lyrics of the current track (`xesam:asText`).
    lyrics_text: RefCell<Option<String>>,
    /// Last position reported via [`Mpris::set_position_us`] (µs).
    last_pos: Cell<i64>,
}

impl std::fmt::Debug for Mpris {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mpris").field("bus_suffix", &BUS_SUFFIX).finish()
    }
}

impl Mpris {
    /// Start the server as `org.mpris.MediaPlayer2.amlite`. Must run on the thread that
    /// owns the glib main context (the GTK thread). Commands go to `cmd_tx`
    /// (use an unbounded channel; commands are dropped if a bounded one is full).
    pub async fn start(cmd_tx: async_channel::Sender<MprisCmd>) -> mpris_server::zbus::Result<Mpris> {
        Self::start_with_suffix(BUS_SUFFIX, cmd_tx).await
    }

    /// Like [`Mpris::start`] with a custom bus-name suffix (e.g. for tests).
    pub async fn start_with_suffix(
        suffix: &str,
        cmd_tx: async_channel::Sender<MprisCmd>,
    ) -> mpris_server::zbus::Result<Mpris> {
        let player = Player::builder(suffix)
            .identity("amlite")
            .desktop_entry("amlite")
            .can_raise(true)
            .can_quit(true)
            .can_play(true)
            .can_pause(true)
            .can_seek(true)
            .can_control(true)
            .can_go_next(true)
            .can_go_previous(true)
            .supported_uri_schemes(Vec::<String>::new())
            .supported_mime_types(Vec::<String>::new())
            .build()
            .await?;
        let player = Rc::new(player);
        let ctx = glib::MainContext::ref_thread_default();
        let track: Rc<RefCell<Option<TrackInfo>>> = Rc::default();

        let send = move |tx: &async_channel::Sender<MprisCmd>, c: MprisCmd| {
            let _ = tx.try_send(c);
        };
        macro_rules! on {
            ($connect:ident, $cmd:expr) => {{
                let tx = cmd_tx.clone();
                player.$connect(move |_| send(&tx, $cmd));
            }};
        }
        on!(connect_play, MprisCmd::Play);
        on!(connect_pause, MprisCmd::Pause);
        on!(connect_play_pause, MprisCmd::PlayPause);
        on!(connect_stop, MprisCmd::Stop);
        on!(connect_next, MprisCmd::Next);
        on!(connect_previous, MprisCmd::Previous);
        on!(connect_raise, MprisCmd::Raise);
        on!(connect_quit, MprisCmd::Quit);
        {
            let tx = cmd_tx.clone();
            player.connect_seek(move |_, off| send(&tx, MprisCmd::Seek(off.as_micros())));
        }
        {
            let tx = cmd_tx.clone();
            let track = track.clone();
            player.connect_set_position(move |_, id, pos| {
                let current = track.borrow().as_ref().map(|t| track_object_path(&t.id));
                if current.as_deref() == Some(id.as_str()) && !pos.is_negative() {
                    send(&tx, MprisCmd::SetPosition(pos.as_micros()));
                }
            });
        }
        {
            let tx = cmd_tx.clone();
            player.connect_set_volume(move |_, v| send(&tx, MprisCmd::Volume(v.clamp(0.0, 1.0))));
        }
        {
            let tx = cmd_tx.clone();
            player.connect_set_shuffle(move |_, on| send(&tx, MprisCmd::SetShuffle(on)));
        }
        {
            let tx = cmd_tx.clone();
            player.connect_set_loop_status(move |_, l| {
                let mode = match l {
                    LoopStatus::None => 0,
                    LoopStatus::Track => 1,
                    LoopStatus::Playlist => 2,
                };
                send(&tx, MprisCmd::SetRepeat(mode));
            });
        }

        ctx.spawn_local(player.run());

        // Serialised property updates / signals. Ends (dropping its `Rc<Player>`)
        // when the `Mpris` — the only sender — is dropped.
        let (ops, rx) = async_channel::unbounded::<Op>();
        let p = player.clone();
        ctx.spawn_local(async move {
            while let Ok(op) = rx.recv().await {
                let r = match op {
                    Op::Metadata(m) => p.set_metadata(m).await,
                    Op::Status(s) => p.set_playback_status(s).await,
                    Op::Seeked(t) => p.seeked(t).await,
                    Op::Volume(v) => p.set_volume(v).await,
                    Op::Shuffle(b) => p.set_shuffle(b).await,
                    Op::Loop(l) => p.set_loop_status(l).await,
                    Op::CanNext(b) => p.set_can_go_next(b).await,
                    Op::CanPrev(b) => p.set_can_go_previous(b).await,
                };
                if let Err(e) = r {
                    eprintln!("amlite: mpris: {e}");
                }
            }
        });
        Ok(Mpris { player, ops, track, lyrics_text: RefCell::new(None), last_pos: Cell::new(0) })
    }

    fn op(&self, op: Op) {
        let _ = self.ops.try_send(op);
    }

    fn push_metadata(&self) {
        if let Some(t) = self.track.borrow().as_ref() {
            self.op(Op::Metadata(build_metadata(t, self.lyrics_text.borrow().as_deref())));
        }
    }

    /// Set the current track. On a track change this resets `Position` to 0,
    /// drops the previous track's lyrics, emits `Metadata` and then `Seeked(0)`, so
    /// clients stop extrapolating the old position. Re-setting the same track only
    /// re-emits `Metadata` if something changed.
    pub fn set_track(&self, t: &TrackInfo) {
        let changed_track = self.track.borrow().as_ref().is_none_or(|old| old.id != t.id);
        *self.track.borrow_mut() = Some(t.clone());
        if changed_track {
            *self.lyrics_text.borrow_mut() = None;
        }
        self.push_metadata();
        if changed_track {
            self.player.set_position(Time::ZERO);
            self.last_pos.set(0);
            self.op(Op::Seeked(Time::ZERO));
        }
    }

    /// Full plain lyrics of the current track for `xesam:asText` (`None`/blank omits the key).
    pub fn set_lyrics_text(&self, text: Option<&str>) {
        let text = text.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        if *self.lyrics_text.borrow() == text {
            return;
        }
        *self.lyrics_text.borrow_mut() = text;
        self.push_metadata();
    }

    /// Clear metadata (nothing playing) and set status to Stopped, position 0.
    pub fn clear(&self) {
        *self.track.borrow_mut() = None;
        *self.lyrics_text.borrow_mut() = None;
        self.player.set_position(Time::ZERO);
        self.last_pos.set(0);
        self.op(Op::Metadata(Metadata::new()));
        self.op(Op::Status(PlaybackStatus::Stopped));
    }

    /// Playing / Paused.
    pub fn set_playing(&self, playing: bool) {
        self.op(Op::Status(if playing { PlaybackStatus::Playing } else { PlaybackStatus::Paused }));
    }

    /// Stopped (position 0; metadata kept, see [`Mpris::clear`]).
    pub fn set_stopped(&self) {
        self.player.set_position(Time::ZERO);
        self.last_pos.set(0);
        self.op(Op::Status(PlaybackStatus::Stopped));
    }

    /// Update the position (µs). Regular progress is silent (clients poll `Position`
    /// and extrapolate); a jump of more than [`JUMP_US`] (seek, repeat, engine
    /// resync) also emits `Seeked`.
    pub fn set_position_us(&self, us: i64) {
        let us = us.max(0);
        let jumped = (us - self.last_pos.get()).abs() > JUMP_US;
        self.last_pos.set(us);
        self.player.set_position(Time::from_micros(us));
        if jumped {
            self.op(Op::Seeked(Time::from_micros(us)));
        }
    }

    /// Update the position and always emit `Seeked`.
    pub fn seeked(&self, us: i64) {
        let t = Time::from_micros(us.max(0));
        self.last_pos.set(us.max(0));
        self.player.set_position(t);
        self.op(Op::Seeked(t));
    }

    /// Volume 0.0..=1.0.
    pub fn set_volume(&self, v: f64) {
        self.op(Op::Volume(v.clamp(0.0, 1.0)));
    }

    pub fn set_can_go_next(&self, b: bool) {
        self.op(Op::CanNext(b));
    }

    pub fn set_can_go_prev(&self, b: bool) {
        self.op(Op::CanPrev(b));
    }

    pub fn set_shuffle(&self, on: bool) {
        self.op(Op::Shuffle(on));
    }

    /// Engine repeat mode: 0 none, 1 one, 2 all.
    pub fn set_repeat(&self, mode: u8) {
        let l = match mode {
            1 => LoopStatus::Track,
            2 => LoopStatus::Playlist,
            _ => LoopStatus::None,
        };
        self.op(Op::Loop(l));
    }

    /// The well-known bus name we own.
    pub fn bus_name(&self) -> String {
        format!("org.mpris.MediaPlayer2.{BUS_SUFFIX}")
    }

    /// Drop the server, releasing the bus name once pending tasks finish.
    pub fn shutdown(self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_paths() {
        assert_eq!(track_object_path("1440818588"), "/org/amlite/track/1440818588");
        assert_eq!(track_object_path("i.AbC-12"), "/org/amlite/track/i_AbC_12");
        assert_eq!(track_object_path("ü"), "/org/amlite/track/_");
        assert_eq!(track_object_path(""), "/org/mpris/MediaPlayer2/TrackList/NoTrack");
        for id in ["1", "i.x", "pl.u-abc", "ü/..", ""] {
            assert!(TrackId::try_from(track_object_path(id)).is_ok(), "{id}");
        }
    }

    #[test]
    fn metadata_fields() {
        let t = TrackInfo {
            id: "123".into(),
            name: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            artwork_url: "https://x/{w}x{h}bb.jpg".into(),
            duration_ms: 185_500,
            genres: vec!["Pop".into(), "Music".into()],
            ..Default::default()
        };
        let m = build_metadata(&t, Some("  la la  "));
        assert_eq!(m.trackid().unwrap().as_str(), "/org/amlite/track/123");
        assert_eq!(m.title(), Some("Song"));
        assert_eq!(m.artist(), Some(vec!["Artist".to_string()]));
        assert_eq!(m.album(), Some("Album"));
        assert_eq!(m.length(), Some(Time::from_millis(185_500)));
        assert_eq!(m.art_url().as_deref(), Some("https://x/600x600bb.jpg"));
        assert_eq!(m.url().as_deref(), Some("https://music.apple.com/song/123"));
        assert_eq!(m.lyrics(), Some("la la"));
        assert_eq!(m.genre(), Some(vec!["Pop".to_string()]));
        let m2 = build_metadata(&t, Some("   "));
        assert_eq!(m2.lyrics(), None);
        let empty = build_metadata(&TrackInfo::default(), None);
        assert_eq!(empty.title(), None);
        assert_eq!(empty.trackid(), Some(TrackId::NO_TRACK));
    }
}
