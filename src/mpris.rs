//! MPRIS (`org.mpris.MediaPlayer2.amlite`) on the glib main loop, with all four
//! interfaces: the root, `Player`, `TrackList` (the play queue) and `Playlists` (the
//! user's library playlists).
//!
//! Built on `mpris_server::LocalServer` (`!Send`, `Rc`-based). All D-Bus traffic is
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
//! The track's lyrics go into `xesam:asText`: timed (enhanced) LRC when synced, so GNOME
//! "Dynamic Music Pill" can sync its own view from them; the live line is pushed
//! separately, see [`crate::traylyric`]. Every state change is applied in order by one
//! task, and a track change emits `Metadata` followed by `Seeked(0)`.
//!
//! Besides the standard `xesam:` keys the metadata carries `amlite:explicit` (bool) and
//! `amlite:audioTraits` (`as`, e.g. `lossless`, `atmos`).

use std::cell::RefCell;
use std::rc::Rc;

use gtk::glib;
use mpris_server::zbus::{self, fdo};
use mpris_server::{
    LocalPlayerInterface, LocalPlaylistsInterface, LocalRootInterface, LocalServer, LocalTrackListInterface,
    LoopStatus, Metadata, PlaybackRate, PlaybackStatus, Playlist, PlaylistId, PlaylistOrdering, PlaylistsProperty,
    Property, Signal, Time, TrackId, TrackListProperty, TrackListSignal, Uri, Volume,
};

use crate::model::TrackInfo;

/// Bus name suffix: `org.mpris.MediaPlayer2.amlite`.
pub const BUS_SUFFIX: &str = "amlite";
/// Artwork size used for `mpris:artUrl`.
pub const ART_SIZE: u32 = 600;

/// What an Apple Music link points at (from `OpenUri` / `AddTrack`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Song,
    Album,
    Playlist,
    Station,
}

impl LinkKind {
    /// The engine's `setQueue` kind.
    pub fn queue_kind(self) -> &'static str {
        match self {
            LinkKind::Song => "song",
            LinkKind::Album => "album",
            LinkKind::Playlist => "playlist",
            LinkKind::Station => "station",
        }
    }
}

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
    /// Play something from an Apple Music link right away (`OpenUri`).
    Open { kind: LinkKind, id: String },
    /// Jump to this queue index (`TrackList.GoTo`).
    GoTo(usize),
    /// Remove this queue index (`TrackList.RemoveTrack`; never the current track).
    Remove(usize),
    /// Queue a song (`TrackList.AddTrack`): right after the current track when `next`,
    /// else at the end; `play` also skips to it.
    AddSong { id: String, next: bool, play: bool },
    /// Play a library playlist (`Playlists.ActivatePlaylist`), by its Apple id.
    ActivatePlaylist(String),
}

/// A playlist offered over `org.mpris.MediaPlayer2.Playlists`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlaylistEntry {
    /// Apple id (`p.…` for library playlists, `pl.…` for catalog ones).
    pub id: String,
    pub name: String,
    /// Artwork URL (already sized), or empty.
    pub art_url: String,
}

/// What the app knows about the current track beyond [`TrackInfo`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackStats {
    /// Apple rating: 1 loved, -1 disliked, 0 none; `None` while unknown.
    pub rating: Option<i64>,
    /// Plays recorded in the local history.
    pub play_count: u32,
    /// Unix seconds of the last recorded play.
    pub last_played: Option<i64>,
}

fn sanitize(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' }).collect()
}

/// Object path used as `mpris:trackid` for an Apple Music id:
/// `/org/amlite/track/<id>` with every char outside `[A-Za-z0-9_]` replaced by `_`.
/// An empty id maps to `/org/mpris/MediaPlayer2/TrackList/NoTrack`.
pub fn track_object_path(id: &str) -> String {
    if id.is_empty() {
        return "/org/mpris/MediaPlayer2/TrackList/NoTrack".into();
    }
    format!("/org/amlite/track/{}", sanitize(id))
}

/// Track ids for a queue: [`track_object_path`], made unique for songs queued more than
/// once (`…_2`, `…_3`) and for entries without an id.
pub fn queue_track_ids(items: &[TrackInfo]) -> Vec<String> {
    let mut seen = std::collections::HashMap::<String, u32>::new();
    items
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let base = if t.id.is_empty() { format!("/org/amlite/track/_{i}") } else { track_object_path(&t.id) };
            let n = seen.entry(base.clone()).or_insert(0);
            *n += 1;
            if *n == 1 { base } else { format!("{base}_{n}") }
        })
        .collect()
}

/// Object path for a playlist: `/org/amlite/playlist/<id>`.
pub fn playlist_object_path(id: &str) -> String {
    if id.is_empty() {
        return "/org/amlite/playlist/_".into();
    }
    format!("/org/amlite/playlist/{}", sanitize(id))
}

fn track_id(path: &str) -> TrackId {
    TrackId::try_from(path.to_string()).unwrap_or(TrackId::NO_TRACK)
}

/// Parse an Apple Music link (`https://music.apple.com/…` or `music://music.apple.com/…`):
/// `/album/<name>/<id>?i=<song>` and `/song/…/<id>` are songs, other `/album/…`,
/// `/playlist/…` and `/station/…` links play the container.
pub fn parse_apple_link(uri: &str) -> Option<(LinkKind, String)> {
    let rest = uri.strip_prefix("https://").or_else(|| uri.strip_prefix("music://")).or_else(|| uri.strip_prefix("itms://"))?;
    let rest = rest.strip_prefix("music.apple.com/").or_else(|| rest.strip_prefix("itunes.apple.com/"))?;
    let rest = rest.split('#').next().unwrap_or("");
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let pos = segs.iter().position(|s| matches!(*s, "album" | "song" | "playlist" | "station"))?;
    let id = segs.last().filter(|_| segs.len() > pos + 1)?.to_string();
    let song_param = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("i="))
        .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()));
    let kind = match segs[pos] {
        "album" if song_param.is_some() => return Some((LinkKind::Song, song_param.unwrap().to_string())),
        "album" => LinkKind::Album,
        "song" => LinkKind::Song,
        "playlist" => LinkKind::Playlist,
        _ => LinkKind::Station,
    };
    Some((kind, id))
}

/// `YYYY-MM-DD` / `YYYY-MM` / `YYYY` → ISO 8601 date-time at midnight UTC.
fn iso_date(d: &str) -> Option<String> {
    let parts: Vec<&str> = d.trim().split('-').collect();
    let ok = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    match parts.as_slice() {
        [y] if ok(y, 4) => Some(format!("{y}-01-01T00:00:00Z")),
        [y, m] if ok(y, 4) && ok(m, 2) => Some(format!("{y}-{m}-01T00:00:00Z")),
        [y, m, day] if ok(y, 4) && ok(m, 2) && ok(day, 2) => Some(format!("{y}-{m}-{day}T00:00:00Z")),
        _ => None,
    }
}

fn iso_unix(t: i64) -> Option<String> {
    glib::DateTime::from_unix_utc(t).ok()?.format("%Y-%m-%dT%H:%M:%SZ").ok().map(String::from)
}

/// Metadata of a track from [`TrackInfo`] alone, under the given `mpris:trackid`.
fn base_metadata(t: &TrackInfo, trackid: &str) -> Metadata {
    let mut m = Metadata::new();
    m.set_trackid(Some(track_id(trackid)));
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
    if let Some(u) = crate::discord::song_url(t.catalog_or_id()) {
        m.set_url(Some(u));
    }
    let genres: Vec<String> = t.genres.iter().filter(|g| *g != "Music").cloned().collect();
    if !genres.is_empty() {
        m.set_genre(Some(genres));
    }
    if t.track_number > 0 {
        m.set_track_number(Some(t.track_number as i32));
    }
    if t.disc_number > 0 {
        m.set_disc_number(Some(t.disc_number as i32));
    }
    if !t.composer.is_empty() {
        // Apple joins several composers with ", " / " & ".
        let names: Vec<String> = t
            .composer
            .split([',', '&'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        m.set_composer(Some(names));
    }
    if let Some(d) = iso_date(&t.release_date) {
        m.set_content_created(Some(d));
    }
    if t.explicit {
        m.set("amlite:explicit", Some(true));
    }
    if !t.audio_traits.is_empty() {
        m.set("amlite:audioTraits", Some(t.audio_traits.clone()));
    }
    m
}

/// Build the MPRIS metadata map for a track (+ optional lyrics for `xesam:asText`).
pub fn build_metadata(t: &TrackInfo, lyrics: Option<&str>) -> Metadata {
    let mut m = base_metadata(t, &track_object_path(&t.id));
    if let Some(l) = lyrics.map(str::trim).filter(|l| !l.is_empty()) {
        m.set_lyrics(Some(l.to_string()));
    }
    m
}

fn apply_stats(m: &mut Metadata, s: &TrackStats) {
    match s.rating {
        Some(1) => m.set_user_rating(Some(1.0)),
        Some(-1) => m.set_user_rating(Some(0.0)),
        _ => {}
    }
    if s.play_count > 0 {
        m.set_use_count(Some(s.play_count.min(i32::MAX as u32) as i32));
    }
    if let Some(t) = s.last_played.and_then(iso_unix) {
        m.set_last_used(Some(t));
    }
}

/// Everything the D-Bus side reads.
struct State {
    status: PlaybackStatus,
    loop_status: LoopStatus,
    shuffle: bool,
    volume: f64,
    position_us: i64,
    can_next: bool,
    can_prev: bool,
    track: Option<TrackInfo>,
    lyrics: Option<String>,
    stats: TrackStats,
    /// What `Metadata` currently reports.
    metadata: Metadata,
    queue: Vec<TrackInfo>,
    queue_ids: Vec<String>,
    queue_pos: i64,
    playlists: Vec<PlaylistEntry>,
    active_playlist: Option<PlaylistEntry>,
}

impl State {
    /// Track id of the current track: its queue entry's when the queue agrees.
    fn current_trackid(&self) -> Option<String> {
        let t = self.track.as_ref()?;
        let p = usize::try_from(self.queue_pos).ok();
        match p.and_then(|p| self.queue.get(p).zip(self.queue_ids.get(p))) {
            Some((q, id)) if q.id == t.id => Some(id.clone()),
            _ => Some(track_object_path(&t.id)),
        }
    }

    fn current_metadata(&self) -> Metadata {
        let Some(t) = self.track.as_ref() else { return Metadata::new() };
        let mut m = base_metadata(t, &self.current_trackid().unwrap_or_default());
        if let Some(l) = self.lyrics.as_deref() {
            m.set_lyrics(Some(l.to_string()));
        }
        apply_stats(&mut m, &self.stats);
        m
    }

    fn queue_metadata(&self, i: usize) -> Metadata {
        let id = &self.queue_ids[i];
        if Some(id) == self.current_trackid().as_ref() {
            return self.current_metadata();
        }
        base_metadata(&self.queue[i], id)
    }

    fn playlist(e: &PlaylistEntry) -> Playlist {
        Playlist {
            id: PlaylistId::try_from(playlist_object_path(&e.id)).unwrap_or_else(|_| {
                PlaylistId::try_from("/org/amlite/playlist/_").expect("valid path")
            }),
            name: e.name.clone(),
            icon: e.art_url.clone(),
        }
    }
}

/// The D-Bus implementation: answers from [`State`], forwards actions as [`MprisCmd`].
struct Imp {
    st: Rc<RefCell<State>>,
    tx: async_channel::Sender<MprisCmd>,
}

impl Imp {
    fn send(&self, c: MprisCmd) {
        let _ = self.tx.try_send(c);
    }

    fn queue_index(&self, id: &TrackId) -> Option<usize> {
        self.st.borrow().queue_ids.iter().position(|q| q == id.as_str())
    }
}

impl LocalRootInterface for Imp {
    async fn raise(&self) -> fdo::Result<()> {
        self.send(MprisCmd::Raise);
        Ok(())
    }
    async fn quit(&self) -> fdo::Result<()> {
        self.send(MprisCmd::Quit);
        Ok(())
    }
    async fn can_quit(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn set_fullscreen(&self, _fullscreen: bool) -> zbus::Result<()> {
        Ok(())
    }
    async fn can_set_fullscreen(&self) -> fdo::Result<bool> {
        Ok(false)
    }
    async fn can_raise(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn has_track_list(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn identity(&self) -> fdo::Result<String> {
        Ok("amlite".into())
    }
    async fn desktop_entry(&self) -> fdo::Result<String> {
        Ok("amlite".into())
    }
    async fn supported_uri_schemes(&self) -> fdo::Result<Vec<String>> {
        Ok(vec!["https".into(), "music".into(), "itms".into()])
    }
    async fn supported_mime_types(&self) -> fdo::Result<Vec<String>> {
        Ok(vec![])
    }
}

impl LocalPlayerInterface for Imp {
    async fn next(&self) -> fdo::Result<()> {
        self.send(MprisCmd::Next);
        Ok(())
    }
    async fn previous(&self) -> fdo::Result<()> {
        self.send(MprisCmd::Previous);
        Ok(())
    }
    async fn pause(&self) -> fdo::Result<()> {
        self.send(MprisCmd::Pause);
        Ok(())
    }
    async fn play_pause(&self) -> fdo::Result<()> {
        self.send(MprisCmd::PlayPause);
        Ok(())
    }
    async fn stop(&self) -> fdo::Result<()> {
        self.send(MprisCmd::Stop);
        Ok(())
    }
    async fn play(&self) -> fdo::Result<()> {
        self.send(MprisCmd::Play);
        Ok(())
    }
    async fn seek(&self, offset: Time) -> fdo::Result<()> {
        self.send(MprisCmd::Seek(offset.as_micros()));
        Ok(())
    }
    async fn set_position(&self, track_id: TrackId, position: Time) -> fdo::Result<()> {
        let current = self.st.borrow().current_trackid();
        if current.as_deref() == Some(track_id.as_str()) && !position.is_negative() {
            self.send(MprisCmd::SetPosition(position.as_micros()));
        }
        Ok(())
    }
    async fn open_uri(&self, uri: String) -> fdo::Result<()> {
        let (kind, id) =
            parse_apple_link(&uri).ok_or_else(|| fdo::Error::InvalidArgs(format!("not an Apple Music link: {uri}")))?;
        self.send(MprisCmd::Open { kind, id });
        Ok(())
    }
    async fn playback_status(&self) -> fdo::Result<PlaybackStatus> {
        Ok(self.st.borrow().status)
    }
    async fn loop_status(&self) -> fdo::Result<LoopStatus> {
        Ok(self.st.borrow().loop_status)
    }
    async fn set_loop_status(&self, l: LoopStatus) -> zbus::Result<()> {
        self.send(MprisCmd::SetRepeat(match l {
            LoopStatus::None => 0,
            LoopStatus::Track => 1,
            LoopStatus::Playlist => 2,
        }));
        Ok(())
    }
    async fn rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }
    async fn set_rate(&self, _rate: PlaybackRate) -> zbus::Result<()> {
        Ok(())
    }
    async fn shuffle(&self) -> fdo::Result<bool> {
        Ok(self.st.borrow().shuffle)
    }
    async fn set_shuffle(&self, on: bool) -> zbus::Result<()> {
        self.send(MprisCmd::SetShuffle(on));
        Ok(())
    }
    async fn metadata(&self) -> fdo::Result<Metadata> {
        Ok(self.st.borrow().metadata.clone())
    }
    async fn volume(&self) -> fdo::Result<Volume> {
        Ok(self.st.borrow().volume)
    }
    async fn set_volume(&self, v: Volume) -> zbus::Result<()> {
        self.send(MprisCmd::Volume(v.clamp(0.0, 1.0)));
        Ok(())
    }
    async fn position(&self) -> fdo::Result<Time> {
        Ok(Time::from_micros(self.st.borrow().position_us))
    }
    async fn minimum_rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }
    async fn maximum_rate(&self) -> fdo::Result<PlaybackRate> {
        Ok(1.0)
    }
    async fn can_go_next(&self) -> fdo::Result<bool> {
        Ok(self.st.borrow().can_next)
    }
    async fn can_go_previous(&self) -> fdo::Result<bool> {
        Ok(self.st.borrow().can_prev)
    }
    async fn can_play(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn can_pause(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn can_seek(&self) -> fdo::Result<bool> {
        Ok(true)
    }
    async fn can_control(&self) -> fdo::Result<bool> {
        Ok(true)
    }
}

impl LocalTrackListInterface for Imp {
    async fn get_tracks_metadata(&self, track_ids: Vec<TrackId>) -> fdo::Result<Vec<Metadata>> {
        let st = self.st.borrow();
        Ok(track_ids
            .iter()
            .filter_map(|id| st.queue_ids.iter().position(|q| q == id.as_str()))
            .map(|i| st.queue_metadata(i))
            .collect())
    }
    async fn add_track(&self, uri: Uri, after_track: TrackId, set_as_current: bool) -> fdo::Result<()> {
        let id = match parse_apple_link(&uri) {
            Some((LinkKind::Song, id)) => id,
            _ => return Err(fdo::Error::InvalidArgs(format!("not an Apple Music song link: {uri}"))),
        };
        // The engine can insert right after the current track or append; anything
        // positioned at or before the current track goes next.
        let (cur, len) = {
            let st = self.st.borrow();
            (st.queue_pos, st.queue.len())
        };
        let after = if after_track == TrackId::NO_TRACK { Some(-1) } else { self.queue_index(&after_track).map(|i| i as i64) };
        let next = set_as_current || after.is_none_or(|a| a <= cur) || len == 0;
        self.send(MprisCmd::AddSong { id, next, play: set_as_current });
        Ok(())
    }
    async fn remove_track(&self, track_id: TrackId) -> fdo::Result<()> {
        let i = self.queue_index(&track_id).ok_or_else(|| fdo::Error::InvalidArgs("unknown track".into()))?;
        if i as i64 == self.st.borrow().queue_pos {
            return Err(fdo::Error::Failed("the current track can't be removed".into()));
        }
        self.send(MprisCmd::Remove(i));
        Ok(())
    }
    async fn go_to(&self, track_id: TrackId) -> fdo::Result<()> {
        let i = self.queue_index(&track_id).ok_or_else(|| fdo::Error::InvalidArgs("unknown track".into()))?;
        self.send(MprisCmd::GoTo(i));
        Ok(())
    }
    async fn tracks(&self) -> fdo::Result<Vec<TrackId>> {
        Ok(self.st.borrow().queue_ids.iter().map(|p| track_id(p)).collect())
    }
    async fn can_edit_tracks(&self) -> fdo::Result<bool> {
        Ok(true)
    }
}

impl LocalPlaylistsInterface for Imp {
    async fn activate_playlist(&self, playlist_id: PlaylistId) -> fdo::Result<()> {
        let id = {
            let st = self.st.borrow();
            st.playlists.iter().chain(st.active_playlist.as_ref()).find(|p| playlist_object_path(&p.id) == playlist_id.as_str()).map(|p| p.id.clone())
        };
        match id {
            Some(id) => {
                self.send(MprisCmd::ActivatePlaylist(id));
                Ok(())
            }
            None => Err(fdo::Error::InvalidArgs("unknown playlist".into())),
        }
    }
    async fn get_playlists(
        &self,
        index: u32,
        max_count: u32,
        order: PlaylistOrdering,
        reverse_order: bool,
    ) -> fdo::Result<Vec<Playlist>> {
        let st = self.st.borrow();
        let mut v: Vec<&PlaylistEntry> = st.playlists.iter().collect();
        if order == PlaylistOrdering::Alphabetical {
            v.sort_by_cached_key(|p| p.name.to_lowercase());
        }
        if reverse_order {
            v.reverse();
        }
        Ok(v.into_iter().skip(index as usize).take(max_count as usize).map(State::playlist).collect())
    }
    async fn playlist_count(&self) -> fdo::Result<u32> {
        Ok(self.st.borrow().playlists.len() as u32)
    }
    async fn orderings(&self) -> fdo::Result<Vec<PlaylistOrdering>> {
        Ok(vec![PlaylistOrdering::UserDefined, PlaylistOrdering::Alphabetical])
    }
    async fn active_playlist(&self) -> fdo::Result<Option<Playlist>> {
        Ok(self.st.borrow().active_playlist.as_ref().map(State::playlist))
    }
}

/// A signal or property change, applied in order by a single task so clients see e.g.
/// `Metadata` → `Seeked(0)` → `PlaybackStatus` in the order they were made.
enum Op {
    Props(Property),
    Seeked(Time),
    TrackListReplaced(Vec<TrackId>, TrackId),
    Playlists(Vec<PlaylistsProperty>),
}

/// Position jumps larger than this (µs) between two updates emit `Seeked`.
pub const JUMP_US: i64 = 2_000_000;

/// Running MPRIS server. Dropping it (or [`Mpris::shutdown`]) releases the bus name.
pub struct Mpris {
    ops: async_channel::Sender<Op>,
    st: Rc<RefCell<State>>,
    /// Keeps the server (and with it the bus name) alive.
    _server: Rc<LocalServer<Imp>>,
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
    pub async fn start(cmd_tx: async_channel::Sender<MprisCmd>) -> zbus::Result<Mpris> {
        Self::start_with_suffix(BUS_SUFFIX, cmd_tx).await
    }

    /// Like [`Mpris::start`] with a custom bus-name suffix (e.g. for tests).
    pub async fn start_with_suffix(suffix: &str, cmd_tx: async_channel::Sender<MprisCmd>) -> zbus::Result<Mpris> {
        let st = Rc::new(RefCell::new(State {
            status: PlaybackStatus::Stopped,
            loop_status: LoopStatus::None,
            shuffle: false,
            volume: 1.0,
            position_us: 0,
            can_next: true,
            can_prev: true,
            track: None,
            lyrics: None,
            stats: TrackStats::default(),
            metadata: Metadata::new(),
            queue: Vec::new(),
            queue_ids: Vec::new(),
            queue_pos: -1,
            playlists: Vec::new(),
            active_playlist: None,
        }));
        let server = Rc::new(LocalServer::new_with_all(suffix, Imp { st: st.clone(), tx: cmd_tx }).await?);
        let ctx = glib::MainContext::ref_thread_default();
        ctx.spawn_local(server.run());

        // Serialised property updates / signals. Ends (dropping its `Rc`) when the
        // `Mpris` — the only sender — is dropped.
        let (ops, rx) = async_channel::unbounded::<Op>();
        let s = server.clone();
        ctx.spawn_local(async move {
            while let Ok(op) = rx.recv().await {
                let r = match op {
                    Op::Props(p) => s.properties_changed([p]).await,
                    Op::Seeked(t) => s.emit(Signal::Seeked { position: t }).await,
                    Op::TrackListReplaced(tracks, current_track) => {
                        match s.track_list_emit(TrackListSignal::TrackListReplaced { tracks, current_track }).await {
                            Ok(()) => s.track_list_properties_changed([TrackListProperty::Tracks]).await,
                            e => e,
                        }
                    }
                    Op::Playlists(p) => s.playlists_properties_changed(p).await,
                };
                if let Err(e) = r {
                    eprintln!("amlite: mpris: {e}");
                }
            }
        });
        Ok(Mpris { ops, st, _server: server })
    }

    fn op(&self, op: Op) {
        let _ = self.ops.try_send(op);
    }

    /// Recompute `Metadata`; emit it if it changed.
    fn refresh_metadata(&self) {
        let m = self.st.borrow().current_metadata();
        if self.st.borrow().metadata == m {
            return;
        }
        self.st.borrow_mut().metadata = m.clone();
        self.op(Op::Props(Property::Metadata(m)));
    }

    /// Set the current track. On a track change this resets `Position` to 0,
    /// drops the previous track's lyrics and stats, emits `Metadata` and then `Seeked(0)`,
    /// so clients stop extrapolating the old position. Re-setting the same track only
    /// re-emits `Metadata` if something changed.
    pub fn set_track(&self, t: &TrackInfo) {
        let changed_track = self.st.borrow().track.as_ref().is_none_or(|old| old.id != t.id);
        {
            let mut st = self.st.borrow_mut();
            st.track = Some(t.clone());
            if changed_track {
                st.lyrics = None;
                st.stats = TrackStats::default();
                st.position_us = 0;
            }
        }
        self.refresh_metadata();
        if changed_track {
            self.op(Op::Seeked(Time::ZERO));
        }
    }

    /// Lyrics of the current track for `xesam:asText` (`None`/blank omits the key):
    /// enhanced LRC for synced lyrics, plain text otherwise.
    pub fn set_lyrics_text(&self, text: Option<&str>) {
        let text = text.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        if self.st.borrow().lyrics == text {
            return;
        }
        self.st.borrow_mut().lyrics = text;
        self.refresh_metadata();
    }

    /// Rating / play count / last play of the current track (`xesam:userRating`,
    /// `xesam:useCount`, `xesam:lastUsed`). Reset on every track change.
    pub fn set_stats(&self, stats: TrackStats) {
        if self.st.borrow().stats == stats {
            return;
        }
        self.st.borrow_mut().stats = stats;
        self.refresh_metadata();
    }

    /// The play queue (`TrackList.Tracks`) and the index of the current item (-1: none).
    /// Emits `TrackListReplaced` when the list of track ids changed.
    pub fn set_queue(&self, items: Vec<TrackInfo>, pos: i64) {
        let ids = queue_track_ids(&items);
        let changed = {
            let mut st = self.st.borrow_mut();
            let changed = st.queue_ids != ids || st.queue_pos != pos;
            st.queue = items;
            st.queue_ids = ids;
            st.queue_pos = pos;
            changed
        };
        // The current track's id may have changed (a song queued twice).
        self.refresh_metadata();
        if changed {
            let st = self.st.borrow();
            let tracks = st.queue_ids.iter().map(|p| track_id(p)).collect();
            let current = st.current_trackid().map_or(TrackId::NO_TRACK, |p| track_id(&p));
            drop(st);
            self.op(Op::TrackListReplaced(tracks, current));
        }
    }

    /// The playlists offered over `Playlists` (`PlaylistCount` changes are emitted).
    pub fn set_playlists(&self, list: Vec<PlaylistEntry>) {
        if self.st.borrow().playlists == list {
            return;
        }
        let n = list.len() as u32;
        self.st.borrow_mut().playlists = list;
        self.op(Op::Playlists(vec![PlaylistsProperty::PlaylistCount(n)]));
    }

    /// The playlist being played (`ActivePlaylist`), or `None`.
    pub fn set_active_playlist(&self, p: Option<PlaylistEntry>) {
        if self.st.borrow().active_playlist == p {
            return;
        }
        self.st.borrow_mut().active_playlist = p.clone();
        self.op(Op::Playlists(vec![PlaylistsProperty::ActivePlaylist(p.as_ref().map(State::playlist))]));
    }

    /// Clear metadata (nothing playing) and set status to Stopped, position 0.
    pub fn clear(&self) {
        {
            let mut st = self.st.borrow_mut();
            st.track = None;
            st.lyrics = None;
            st.stats = TrackStats::default();
            st.position_us = 0;
        }
        self.refresh_metadata();
        self.set_status(PlaybackStatus::Stopped);
    }

    fn set_status(&self, s: PlaybackStatus) {
        if self.st.borrow().status == s {
            return;
        }
        self.st.borrow_mut().status = s;
        self.op(Op::Props(Property::PlaybackStatus(s)));
    }

    /// Playing / Paused.
    pub fn set_playing(&self, playing: bool) {
        self.set_status(if playing { PlaybackStatus::Playing } else { PlaybackStatus::Paused });
    }

    /// Stopped (position 0; metadata kept, see [`Mpris::clear`]).
    pub fn set_stopped(&self) {
        self.st.borrow_mut().position_us = 0;
        self.set_status(PlaybackStatus::Stopped);
    }

    /// Update the position (µs). Regular progress is silent (clients poll `Position`
    /// and extrapolate); a jump of more than [`JUMP_US`] (seek, repeat, engine
    /// resync) also emits `Seeked`.
    pub fn set_position_us(&self, us: i64) {
        let us = us.max(0);
        let jumped = (us - self.st.borrow().position_us).abs() > JUMP_US;
        self.st.borrow_mut().position_us = us;
        if jumped {
            self.op(Op::Seeked(Time::from_micros(us)));
        }
    }

    /// Update the position and always emit `Seeked`.
    pub fn seeked(&self, us: i64) {
        let us = us.max(0);
        self.st.borrow_mut().position_us = us;
        self.op(Op::Seeked(Time::from_micros(us)));
    }

    /// Volume 0.0..=1.0.
    pub fn set_volume(&self, v: f64) {
        let v = v.clamp(0.0, 1.0);
        if self.st.borrow().volume == v {
            return;
        }
        self.st.borrow_mut().volume = v;
        self.op(Op::Props(Property::Volume(v)));
    }

    pub fn set_can_go_next(&self, b: bool) {
        if self.st.borrow().can_next == b {
            return;
        }
        self.st.borrow_mut().can_next = b;
        self.op(Op::Props(Property::CanGoNext(b)));
    }

    pub fn set_can_go_prev(&self, b: bool) {
        if self.st.borrow().can_prev == b {
            return;
        }
        self.st.borrow_mut().can_prev = b;
        self.op(Op::Props(Property::CanGoPrevious(b)));
    }

    pub fn set_shuffle(&self, on: bool) {
        if self.st.borrow().shuffle == on {
            return;
        }
        self.st.borrow_mut().shuffle = on;
        self.op(Op::Props(Property::Shuffle(on)));
    }

    /// Engine repeat mode: 0 none, 1 one, 2 all.
    pub fn set_repeat(&self, mode: u8) {
        let l = match mode {
            1 => LoopStatus::Track,
            2 => LoopStatus::Playlist,
            _ => LoopStatus::None,
        };
        if self.st.borrow().loop_status == l {
            return;
        }
        self.st.borrow_mut().loop_status = l;
        self.op(Op::Props(Property::LoopStatus(l)));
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
            assert!(PlaylistId::try_from(playlist_object_path(id)).is_ok(), "{id}");
        }
    }

    #[test]
    fn queue_ids_are_unique() {
        let t = |id: &str| TrackInfo { id: id.into(), ..Default::default() };
        let ids = queue_track_ids(&[t("1"), t("2"), t("1"), t(""), t("1")]);
        assert_eq!(
            ids,
            ["/org/amlite/track/1", "/org/amlite/track/2", "/org/amlite/track/1_2", "/org/amlite/track/_3", "/org/amlite/track/1_3"]
        );
        for id in &ids {
            assert!(TrackId::try_from(id.clone()).is_ok(), "{id}");
        }
    }

    #[test]
    fn apple_links() {
        use LinkKind::*;
        let p = |u: &str| parse_apple_link(u);
        assert_eq!(p("https://music.apple.com/us/album/x/1440818584?i=1440818588"), Some((Song, "1440818588".into())));
        assert_eq!(p("https://music.apple.com/us/album/some-album/1440818584"), Some((Album, "1440818584".into())));
        assert_eq!(p("https://music.apple.com/gb/song/a-song/1440818588"), Some((Song, "1440818588".into())));
        assert_eq!(p("https://music.apple.com/song/1440818588"), Some((Song, "1440818588".into())));
        assert_eq!(p("music://music.apple.com/us/playlist/hits/pl.f4d106fed2bd41149aaacabb233eb5eb"),
            Some((Playlist, "pl.f4d106fed2bd41149aaacabb233eb5eb".into())));
        assert_eq!(p("https://music.apple.com/us/station/x/ra.978194965"), Some((Station, "ra.978194965".into())));
        assert_eq!(p("https://music.apple.com/us/album/x/123?l=en&i=456#top"), Some((Song, "456".into())));
        for bad in ["https://example.com/us/album/x/1", "https://music.apple.com/us/album", "file:///x.mp3", "https://music.apple.com/us/browse"] {
            assert_eq!(p(bad), None, "{bad}");
        }
    }

    #[test]
    fn dates() {
        assert_eq!(iso_date("2019-05-31").as_deref(), Some("2019-05-31T00:00:00Z"));
        assert_eq!(iso_date("2019").as_deref(), Some("2019-01-01T00:00:00Z"));
        assert_eq!(iso_date("May 2019"), None);
        assert_eq!(iso_unix(0).as_deref(), Some("1970-01-01T00:00:00Z"));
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
            track_number: 4,
            disc_number: 2,
            composer: "A. Writer, B. Writer & C".into(),
            release_date: "2020-03-01".into(),
            explicit: true,
            audio_traits: vec!["lossless".into(), "atmos".into()],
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
        assert_eq!(m.track_number(), Some(4));
        assert_eq!(m.disc_number(), Some(2));
        assert_eq!(m.composer(), Some(vec!["A. Writer".to_string(), "B. Writer".into(), "C".into()]));
        assert_eq!(m.content_created().as_deref(), Some("2020-03-01T00:00:00Z"));
        assert!(m.get_value("amlite:explicit").is_some());
        assert!(m.get_value("amlite:audioTraits").is_some());
        let m2 = build_metadata(&t, Some("   "));
        assert_eq!(m2.lyrics(), None);
        let empty = build_metadata(&TrackInfo::default(), None);
        assert_eq!(empty.title(), None);
        assert_eq!(empty.trackid(), Some(TrackId::NO_TRACK));
        assert!(empty.get_value("amlite:explicit").is_none());

        // Library song with a catalog id links to the catalog song.
        let lib = TrackInfo { id: "i.abc".into(), catalog_id: "777".into(), ..Default::default() };
        assert_eq!(build_metadata(&lib, None).url().as_deref(), Some("https://music.apple.com/song/777"));

        let mut m3 = Metadata::new();
        apply_stats(&mut m3, &TrackStats { rating: Some(1), play_count: 7, last_played: Some(0) });
        assert_eq!(m3.user_rating(), Some(1.0));
        assert_eq!(m3.use_count(), Some(7));
        assert_eq!(m3.last_used().as_deref(), Some("1970-01-01T00:00:00Z"));
        let mut m4 = Metadata::new();
        apply_stats(&mut m4, &TrackStats::default());
        assert_eq!(m4.user_rating(), None);
        assert_eq!(m4.use_count(), None);
    }
}
