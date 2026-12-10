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
//! The current lyric line goes into `xesam:asText` (read by GNOME "Dynamic Music Pill").

use std::cell::RefCell;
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

/// Build the MPRIS metadata map for a track (+ optional current lyric line).
pub fn build_metadata(t: &TrackInfo, lyric_line: Option<&str>) -> Metadata {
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
    if let Some(l) = lyric_line.map(str::trim).filter(|l| !l.is_empty()) {
        m.set_lyrics(Some(l.to_string()));
    }
    m
}

/// Running MPRIS server. Dropping it (or [`Mpris::shutdown`]) releases the bus name.
pub struct Mpris {
    player: Rc<Player>,
    ctx: glib::MainContext,
    track: Rc<RefCell<Option<TrackInfo>>>,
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
        Ok(Mpris { player, ctx, track })
    }

    fn spawn<F>(&self, f: impl FnOnce(Rc<Player>) -> F)
    where
        F: std::future::Future<Output = mpris_server::zbus::Result<()>> + 'static,
    {
        let fut = f(self.player.clone());
        self.ctx.spawn_local(async move {
            if let Err(e) = fut.await {
                eprintln!("amlite: mpris: {e}");
            }
        });
    }

    /// Set the current track and lyric line (`xesam:asText`). Cheap to call on every
    /// lyric change: nothing is emitted if the metadata is unchanged.
    pub fn set_track(&self, t: &TrackInfo, lyric_line: Option<&str>) {
        let md = build_metadata(t, lyric_line);
        let changed_track = self.track.borrow().as_ref().is_none_or(|old| old.id != t.id);
        *self.track.borrow_mut() = Some(t.clone());
        if changed_track {
            self.player.set_position(Time::ZERO);
        }
        self.spawn(move |p| async move { p.set_metadata(md).await });
    }

    /// Update only the lyric line for the current track.
    pub fn set_lyric_line(&self, lyric_line: Option<&str>) {
        let t = self.track.borrow().clone();
        if let Some(t) = t {
            self.set_track(&t, lyric_line);
        }
    }

    /// Clear metadata (nothing playing) and set status to Stopped.
    pub fn clear(&self) {
        *self.track.borrow_mut() = None;
        self.player.set_position(Time::ZERO);
        self.spawn(|p| async move {
            p.set_metadata(Metadata::new()).await?;
            p.set_playback_status(PlaybackStatus::Stopped).await
        });
    }

    /// Playing / Paused.
    pub fn set_playing(&self, playing: bool) {
        let s = if playing { PlaybackStatus::Playing } else { PlaybackStatus::Paused };
        self.spawn(move |p| async move { p.set_playback_status(s).await });
    }

    /// Stopped.
    pub fn set_stopped(&self) {
        self.spawn(|p| async move { p.set_playback_status(PlaybackStatus::Stopped).await });
    }

    /// Update the position (µs) silently — clients poll `Position` and extrapolate.
    /// Call [`Mpris::seeked`] instead after a real seek.
    pub fn set_position_us(&self, us: i64) {
        self.player.set_position(Time::from_micros(us.max(0)));
    }

    /// Update the position and emit `Seeked` (call only on actual seeks / jumps).
    pub fn seeked(&self, us: i64) {
        let t = Time::from_micros(us.max(0));
        self.player.set_position(t);
        self.spawn(move |p| async move { p.seeked(t).await });
    }

    /// Volume 0.0..=1.0.
    pub fn set_volume(&self, v: f64) {
        let v = v.clamp(0.0, 1.0);
        self.spawn(move |p| async move { p.set_volume(v).await });
    }

    pub fn set_can_go_next(&self, b: bool) {
        self.spawn(move |p| async move { p.set_can_go_next(b).await });
    }

    pub fn set_can_go_prev(&self, b: bool) {
        self.spawn(move |p| async move { p.set_can_go_previous(b).await });
    }

    pub fn set_shuffle(&self, on: bool) {
        self.spawn(move |p| async move { p.set_shuffle(on).await });
    }

    /// Engine repeat mode: 0 none, 1 one, 2 all.
    pub fn set_repeat(&self, mode: u8) {
        let l = match mode {
            1 => LoopStatus::Track,
            2 => LoopStatus::Playlist,
            _ => LoopStatus::None,
        };
        self.spawn(move |p| async move { p.set_loop_status(l).await });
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
