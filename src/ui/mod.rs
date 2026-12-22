//! Main window: wires the Blueprint UI to the engine, lyrics, history, MPRIS and integrations.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::{json, Value};

use amlite::config::{Autoplay, Config, Quality};
use amlite::history::History;
use amlite::lyrics::{self, Lyrics};
use amlite::model::TrackInfo;

use crate::art;
use crate::engine::Engine;
use crate::integrations::{Integrations, IntegMsg};

mod artist;
mod compact;
mod controls;
mod layout;
mod library;
mod nowplaying;
mod pages;
mod remote;
mod search;

/// Re-renders a page (the back button's history): pages are refilled in place, so going
/// back re-opens the page rather than just re-showing its widget.
type Route = Rc<dyn Fn(&Rc<App>)>;

/// What the big button on the status page does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum StatusAction {
    None,
    SignIn,
    Settings,
    Restart,
}

/// What the "list" page is currently showing, so Play/Shuffle/row activation know what to queue.
#[derive(Default, Clone)]
struct ListCtx {
    /// "album" | "playlist" | "songs"
    kind: String,
    /// container id for album/playlist
    id: String,
    tracks: Vec<TrackInfo>,
    next: Option<String>,
    /// Page size for "Load more" (Apple's `next` links don't carry the limit).
    limit: u32,
}

pub struct Ui {
    pub window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    split: adw::NavigationSplitView,
    sidebar_list: gtk::ListBox,
    sidebar_playlists: gtk::ListBox,
    sidebar_playlists_header: gtk::Label,
    queue_split: adw::OverlaySplitView,
    lyrics_split: adw::OverlaySplitView,
    queue_toggle: gtk::ToggleButton,
    lyrics_toggle: gtk::ToggleButton,
    seek_box: gtk::Box,
    volume_box: gtk::Box,
    compact_button: gtk::Button,
    np_button: gtk::Button,
    mini_button: gtk::Button,
    now_button: gtk::Button,
    browse_box: gtk::Box,
    browse_scroll: gtk::ScrolledWindow,
    content_page: adw::NavigationPage,
    back_button: gtk::Button,
    account_button: gtk::Button,
    stack: gtk::Stack,
    status_page: adw::StatusPage,
    status_button: gtk::Button,
    status_spinner: gtk::Spinner,
    status_alt_button: gtk::Button,
    search_entry: gtk::SearchEntry,
    search_results: gtk::Box,
    list_scroll: gtk::ScrolledWindow,
    list_art: gtk::Image,
    list_title: gtk::Label,
    list_subtitle: gtk::Label,
    list_play: gtk::Button,
    list_shuffle: gtk::Button,
    list_add: gtk::Button,
    list_love: gtk::ToggleButton,
    list_tracks: gtk::ListBox,
    list_more: gtk::Button,
    grid_title: gtk::Label,
    grid_flow: gtk::FlowBox,
    grid_more: gtk::Button,
    queue_mode_label: gtk::Label,
    queue_list: gtk::ListBox,
    queue_clear: gtk::Button,
    lyrics_scroll: gtk::ScrolledWindow,
    lyrics_box: gtk::Box,
    now_art: gtk::Image,
    now_title: gtk::Label,
    now_artist: gtk::Label,
    shuffle_button: gtk::ToggleButton,
    prev_button: gtk::Button,
    play_button: gtk::Button,
    next_button: gtk::Button,
    repeat_button: gtk::Button,
    pos_label: gtk::Label,
    seek_scale: gtk::Scale,
    seek_adj: gtk::Adjustment,
    dur_label: gtk::Label,
    autoplay_dropdown: gtk::DropDown,
    volume_adj: gtk::Adjustment,
    // settings
    set_web_token: adw::SwitchRow,
    set_token: adw::PasswordEntryRow,
    set_team: adw::EntryRow,
    set_key_id: adw::EntryRow,
    set_p8: adw::EntryRow,
    set_origin: adw::EntryRow,
    set_autoplay: adw::ComboRow,
    set_quality: adw::ComboRow,
    set_crossfade: adw::SpinRow,
    set_low_memory: adw::SwitchRow,
    set_artwork_accent: adw::SwitchRow,
    set_discord: adw::SwitchRow,
    set_discord_id: adw::EntryRow,
    set_lastfm: adw::SwitchRow,
    set_lastfm_key: adw::EntryRow,
    set_lastfm_secret: adw::PasswordEntryRow,
    set_lastfm_user: adw::EntryRow,
    set_lastfm_pass: adw::PasswordEntryRow,
    set_save: gtk::Button,
}

pub struct App {
    pub ui: Ui,
    pub engine: Rc<Engine>,
    pub cfg: RefCell<Config>,
    pub mock: bool,
    pub history: RefCell<History>,
    integ: Integrations,
    pub mpris: RefCell<Option<amlite::mpris::Mpris>>,
    /// Live lyric line → GNOME Dynamic Music Pill (`org.gnome.Shell.TrayLyric`).
    tray: amlite::traylyric::TrayLyric,

    authorized: Cell<bool>,
    pub storefront: RefCell<String>,
    pub current: RefCell<Option<TrackInfo>>,
    playing: Cell<bool>,
    position: Cell<f64>,
    duration: Cell<f64>,
    pub queue_pos: Cell<i64>,
    pub queue_len: Cell<i64>,
    repeat: Cell<u8>,
    // scrobble / history accounting for the current track
    played_secs: Cell<f64>,
    started_unix: Cell<u64>,
    scrobbled: Cell<bool>,
    // lyrics
    lyrics: RefCell<Option<Lyrics>>,
    lyric_labels: RefCell<Vec<gtk::Label>>,
    cur_line: Cell<Option<usize>>,
    // navigation
    list_ctx: RefCell<ListCtx>,
    grid_next: RefCell<Option<(String, u32)>>, // (next path, page size)
    /// Pages to return to with the back button: (stack page, header title).
    nav_back: RefCell<Vec<Route>>,
    /// Re-opens the page that is showing now (pushed on `nav_back` when leaving it).
    route: RefCell<Option<Route>>,
    /// The user's library playlists (id, name), for "Add to Playlist".
    library_playlists: RefCell<Vec<(String, String)>>,
    /// Library playlists with artwork, as offered over MPRIS `Playlists`.
    mpris_playlists: RefCell<Vec<amlite::mpris::PlaylistEntry>>,
    /// Album / playlist shown on the list page: (resource type, id, name).
    list_resource: RefCell<Option<(String, String, String)>>,
    /// Set while the love button is updated from the API (not a user click).
    list_love_syncing: Cell<bool>,
    search_history: RefCell<amlite::search_history::SearchHistory>,
    // sleep timer
    sleep_source: RefCell<Option<glib::SourceId>>,
    sleep_end_of_song: Cell<bool>,
    // resume: the queue's ids (cached from the engine), when the session was last saved
    session_ids: RefCell<Vec<String>>,
    session_saved_at: Cell<u64>,
    session_restored: Cell<bool>,
    /// Accent colour from the playing song's artwork.
    accent_css: gtk::CssProvider,
    /// Full-screen Now Playing view and mini player.
    nowplaying: RefCell<Option<Rc<nowplaying::NowPlaying>>>,
    /// Small-window player, and what the layout depends on: the window's size and whether the
    /// user chose to browse the library despite it being small.
    compact: RefCell<Option<Rc<compact::Compact>>>,
    size: Cell<(i32, i32)>,
    browsing: Cell<bool>,
    /// Panels closed for lack of room (lyrics, up next), and how many fitted last time.
    parked: Cell<(bool, bool)>,
    panel_room: Cell<i32>,
    pub(super) search_gen: Cell<u64>,
    /// Bumped whenever the list/grid page is reset, so late API answers for a page the user
    /// already left are dropped instead of being appended to the new one.
    page_gen: Cell<u64>,
    // sign-in state machine
    engine_ready: Cell<bool>,
    needs_token: Cell<bool>,
    /// The user asked to sign in; keep going through engine restarts until done.
    signin_pending: Cell<bool>,
    status_action: Cell<StatusAction>,
    pub mix_busy: Cell<bool>,
}

pub fn fmt_time(secs: f64) -> String {
    let s = if secs.is_finite() && secs > 0.0 { secs as u64 } else { 0 };
    format!("{}:{:02}", s / 60, s % 60)
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Split an API `next` link like "/v1/me/library/songs?offset=100" into (path, params).
pub fn split_next(next: &str) -> (String, Value) {
    let (path, q) = next.split_once('?').unwrap_or((next, ""));
    let mut params = serde_json::Map::new();
    for pair in q.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        let v = glib::Uri::unescape_string(v, None::<&str>).map(|s| s.to_string()).unwrap_or(v.into());
        params.insert(k.to_string(), json!(v));
    }
    (path.to_string(), Value::Object(params))
}

/// Add the page size to a `next` request unless the link already has one.
fn with_limit((path, mut params): (String, Value), limit: u32) -> (String, Value) {
    if limit > 0 && params.get("limit").is_none() {
        params["limit"] = json!(limit.to_string());
    }
    (path, params)
}

pub(super) fn clear_box(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

/// setQueue kind for a playable container resource type.
fn play_kind(resource_type: &str) -> Option<&'static str> {
    match resource_type {
        "albums" | "library-albums" => Some("album"),
        "playlists" | "library-playlists" => Some("playlist"),
        "stations" => Some("station"),
        "songs" | "library-songs" => Some("song"),
        _ => None,
    }
}

fn autoplay_index(mode: Autoplay) -> u32 {
    match mode {
        Autoplay::Off => 0,
        Autoplay::Apple => 1,
        Autoplay::Mix => 2,
    }
}

/// Row order of the "Audio quality" combo in Settings.
fn quality_index(q: Quality) -> u32 {
    match q {
        Quality::High => 0,
        Quality::Standard => 1,
    }
}

fn autoplay_from(i: u32) -> Autoplay {
    match i {
        0 => Autoplay::Off,
        1 => Autoplay::Apple,
        _ => Autoplay::Mix,
    }
}

impl App {
    /// `show`: present the window. Without it (`--background`) the app keeps running hidden until
    /// `amlite open` / `amlite quit`.
    pub fn new(app: &adw::Application, mock: bool, show: bool) -> Rc<App> {
        let b = gtk::Builder::from_resource("/io/github/amlite/window.ui");
        macro_rules! o {
            ($id:literal) => {
                b.object($id).expect(concat!("missing ui object ", $id))
            };
        }
        let ui = Ui {
            window: o!("window"),
            toasts: o!("toasts"),
            split: o!("split"),
            sidebar_list: o!("sidebar_list"),
            sidebar_playlists: o!("sidebar_playlists"),
            sidebar_playlists_header: o!("sidebar_playlists_header"),
            queue_split: o!("queue_split"),
            lyrics_split: o!("lyrics_split"),
            queue_toggle: o!("queue_toggle"),
            lyrics_toggle: o!("lyrics_toggle"),
            seek_box: o!("seek_box"),
            volume_box: o!("volume_box"),
            compact_button: o!("compact_button"),
            np_button: o!("np_button"),
            mini_button: o!("mini_button"),
            now_button: o!("now_button"),
            browse_box: o!("browse_box"),
            browse_scroll: o!("browse_scroll"),
            content_page: o!("content_page"),
            back_button: o!("back_button"),
            account_button: o!("account_button"),
            stack: o!("stack"),
            status_page: o!("status_page"),
            status_button: o!("status_button"),
            status_spinner: o!("status_spinner"),
            status_alt_button: o!("status_alt_button"),
            search_entry: o!("search_entry"),
            search_results: o!("search_results"),
            list_scroll: o!("list_scroll"),
            list_art: o!("list_art"),
            list_title: o!("list_title"),
            list_subtitle: o!("list_subtitle"),
            list_play: o!("list_play"),
            list_shuffle: o!("list_shuffle"),
            list_add: o!("list_add"),
            list_love: o!("list_love"),
            list_tracks: o!("list_tracks"),
            list_more: o!("list_more"),
            grid_title: o!("grid_title"),
            grid_flow: o!("grid_flow"),
            grid_more: o!("grid_more"),
            queue_mode_label: o!("queue_mode_label"),
            queue_list: o!("queue_list"),
            queue_clear: o!("queue_clear"),
            lyrics_scroll: o!("lyrics_scroll"),
            lyrics_box: o!("lyrics_box"),
            now_art: o!("now_art"),
            now_title: o!("now_title"),
            now_artist: o!("now_artist"),
            shuffle_button: o!("shuffle_button"),
            prev_button: o!("prev_button"),
            play_button: o!("play_button"),
            next_button: o!("next_button"),
            repeat_button: o!("repeat_button"),
            pos_label: o!("pos_label"),
            seek_scale: o!("seek_scale"),
            seek_adj: o!("seek_adj"),
            dur_label: o!("dur_label"),
            autoplay_dropdown: o!("autoplay_dropdown"),
            volume_adj: o!("volume_adj"),
            set_web_token: o!("set_web_token"),
            set_token: o!("set_token"),
            set_team: o!("set_team"),
            set_key_id: o!("set_key_id"),
            set_p8: o!("set_p8"),
            set_origin: o!("set_origin"),
            set_autoplay: o!("set_autoplay"),
            set_quality: o!("set_quality"),
            set_crossfade: o!("set_crossfade"),
            set_low_memory: o!("set_low_memory"),
            set_artwork_accent: o!("set_artwork_accent"),
            set_discord: o!("set_discord"),
            set_discord_id: o!("set_discord_id"),
            set_lastfm: o!("set_lastfm"),
            set_lastfm_key: o!("set_lastfm_key"),
            set_lastfm_secret: o!("set_lastfm_secret"),
            set_lastfm_user: o!("set_lastfm_user"),
            set_lastfm_pass: o!("set_lastfm_pass"),
            set_save: o!("set_save"),
        };
        ui.window.set_application(Some(app));

        let cfg = Config::load();
        let (engine, events) = Engine::new();
        // Mock mode never scrobbles / sets presence for fake songs.
        let integ = Integrations::spawn(&if mock { Config::default() } else { cfg.clone() });
        let this = Rc::new(App {
            ui,
            engine,
            cfg: RefCell::new(cfg),
            mock,
            history: RefCell::new(if mock { History::in_memory() } else { History::load() }),
            integ,
            mpris: RefCell::new(None),
            tray: amlite::traylyric::TrayLyric::new(),
            authorized: Cell::new(false),
            storefront: RefCell::new(String::new()),
            current: RefCell::new(None),
            playing: Cell::new(false),
            position: Cell::new(0.0),
            duration: Cell::new(0.0),
            queue_pos: Cell::new(-1),
            queue_len: Cell::new(0),
            repeat: Cell::new(0),
            played_secs: Cell::new(0.0),
            started_unix: Cell::new(0),
            scrobbled: Cell::new(false),
            lyrics: RefCell::new(None),
            lyric_labels: RefCell::new(Vec::new()),
            cur_line: Cell::new(None),
            list_ctx: RefCell::new(ListCtx::default()),
            grid_next: RefCell::new(None),
            nav_back: RefCell::new(Vec::new()),
            route: RefCell::new(None),
            library_playlists: RefCell::new(Vec::new()),
            mpris_playlists: RefCell::new(Vec::new()),
            list_resource: RefCell::new(None),
            list_love_syncing: Cell::new(false),
            sleep_source: RefCell::new(None),
            sleep_end_of_song: Cell::new(false),
            session_ids: RefCell::new(Vec::new()),
            session_saved_at: Cell::new(0),
            session_restored: Cell::new(false),
            accent_css: gtk::CssProvider::new(),
            nowplaying: RefCell::new(None),
            compact: RefCell::new(None),
            size: Cell::new((0, 0)),
            browsing: Cell::new(false),
            parked: Cell::new((false, false)),
            panel_room: Cell::new(2),
            search_history: RefCell::new(if mock {
                amlite::search_history::SearchHistory::default()
            } else {
                amlite::search_history::SearchHistory::load()
            }),
            search_gen: Cell::new(0),
            page_gen: Cell::new(0),
            engine_ready: Cell::new(false),
            needs_token: Cell::new(false),
            signin_pending: Cell::new(false),
            status_action: Cell::new(StatusAction::None),
            mix_busy: Cell::new(false),
        });

        this.connect_signals(app);
        *this.nowplaying.borrow_mut() = Some(nowplaying::NowPlaying::new(&this));
        this.connect_layout();
        this.load_settings_into_form();

        // Event pump from engine.
        let t = this.clone();
        glib::spawn_future_local(async move {
            while let Ok(ev) = events.recv().await {
                t.handle_event(ev);
            }
        });

        if let Ok(args) = std::env::var("AMLITE_MOCK_ARGS") {
            *this.engine.mock_args.borrow_mut() = args.split_whitespace().map(String::from).collect();
        }
        let env_on = |k: &str| std::env::var(k).is_ok_and(|v| !v.is_empty());
        let tour = std::env::var("AMLITE_TOUR").ok();
        if tour.is_some() && (env_on("AMLITE_TOUR_REAL") || env_on("AMLITE_TOUR_CLICKS")) {
            this.engine.record.set(true);
            // Real account: never start playback or change anything (one stream per account).
            this.engine.dry_run.set(env_on("AMLITE_TOUR_REAL"));
        }
        this.start_mpris();
        this.start_engine();
        if show {
            this.ui.window.present();
        } else {
            // No window to keep the app alive: hold it until `quit`.
            std::mem::forget(app.hold());
        }
        if let Some(dir) = tour {
            if this.engine.record.get() {
                crate::tour::run_clicks(this.clone(), dir.into());
            } else if env_on("AMLITE_TOUR_SIGNIN") {
                crate::tour::run_signin(this.clone(), dir.into());
            } else {
                crate::tour::run(this.clone(), dir.into());
            }
        }
        this
    }

    fn np(&self) -> Option<Rc<nowplaying::NowPlaying>> {
        self.nowplaying.borrow().clone()
    }

    pub fn ui_page(&self) -> Option<String> {
        self.ui.stack.visible_child_name().map(|s| s.to_string())
    }

    /// Type into the search box (used by the screenshot tour).
    pub fn ui_search(&self, q: &str) {
        self.ui.search_entry.set_text(q);
    }

    pub fn toast(&self, msg: &str) {
        eprintln!("[toast] {msg}");
        self.ui.toasts.add_toast(adw::Toast::new(msg));
    }

    pub fn start_engine(self: &Rc<Self>) {
        self.engine_ready.set(false);
        if self.signin_pending.get() {
            self.show_busy("Connecting to Apple Music…", "Starting the playback engine");
        } else {
            self.show_status("Starting…", "Launching the playback engine", StatusAction::None);
            self.ui.status_spinner.set_visible(true);
        }
        let python = self.cfg.borrow().engine.python.clone();
        self.engine.start(if python.is_empty() { "python3" } else { &python }, self.mock);
    }

    fn show_status(&self, title: &str, desc: &str, action: StatusAction) {
        let ui = &self.ui;
        ui.status_page.set_title(title);
        ui.status_page.set_description(Some(desc));
        self.status_action.set(action);
        ui.status_button.set_visible(action != StatusAction::None);
        ui.status_button.set_sensitive(true);
        ui.status_button.set_label(match action {
            StatusAction::SignIn => "Sign in with Apple",
            StatusAction::Settings => "Open Settings",
            StatusAction::Restart => "Try again",
            StatusAction::None => "",
        });
        ui.status_page.set_icon_name(Some(match action {
            StatusAction::SignIn => "avatar-default-symbolic",
            StatusAction::Settings | StatusAction::Restart => "dialog-warning-symbolic",
            StatusAction::None => "audio-x-generic-symbolic",
        }));
        ui.status_spinner.set_visible(false);
        ui.status_spinner.set_spinning(false);
        ui.status_alt_button.set_visible(matches!(action, StatusAction::SignIn | StatusAction::Restart));
        ui.content_page.set_title(if self.authorized.get() { "amlite" } else { "Sign in" });
        ui.sidebar_list.unselect_all();
        ui.sidebar_playlists.unselect_all();
        // The header "Sign in" button is redundant while the sign-in page is showing.
        ui.account_button.set_visible(false);
        ui.stack.set_visible_child_name("status");
    }

    /// Status page with a spinner and no actions (sign-in in progress).
    fn show_busy(&self, title: &str, desc: &str) {
        self.show_status(title, desc, StatusAction::None);
        self.ui.status_page.set_icon_name(Some("avatar-default-symbolic"));
        self.ui.status_spinner.set_visible(true);
        self.ui.status_spinner.set_spinning(true);
    }

    fn show_signin_page(&self) {
        self.show_status(
            "Sign in to Apple Music",
            "Sign in with your Apple ID in Apple's own sign-in window. Your password goes only to Apple; amlite remembers the session afterwards.",
            StatusAction::SignIn,
        );
    }

    // ───────────────────────────── signals ─────────────────────────────

    fn connect_signals(self: &Rc<Self>, app: &adw::Application) {
        let ui = &self.ui;

        // App actions
        let add_action = |name: &str, f: Box<dyn Fn()>| {
            let a = gio::SimpleAction::new(name, None);
            a.connect_activate(move |_, _| f());
            app.add_action(&a);
        };
        let t = self.clone();
        add_action("signout", Box::new(move || {
            let t2 = t.clone();
            glib::spawn_future_local(async move {
                let _ = t2.engine.request(json!({"cmd": "unauthorize"})).await;
                t2.set_authorized(false);
            });
        }));
        let t = self.clone();
        add_action("restart-engine", Box::new(move || t.start_engine()));
        let t = self.clone();
        add_action("about", Box::new(move || {
            adw::AboutDialog::builder()
                .application_name("amlite")
                .application_icon("audio-x-generic")
                .version(env!("CARGO_PKG_VERSION"))
                .comments("A lightweight Apple Music client. Native GTK UI with a hidden, windowless playback engine.")
                .license_type(gtk::License::Gpl30)
                .build()
                .present(Some(&t.ui.window));
        }));
        let t = self.clone();
        add_action("settings", Box::new(move || t.navigate("settings")));
        let t = self.clone();
        add_action("shortcuts", Box::new(move || t.show_shortcuts()));
        app.set_accels_for_action("app.shortcuts", &["<Control>question"]);
        self.add_sleep_action(app);
        self.add_cli_action(app);
        self.connect_shortcuts();
        self.install_accent_provider();
        app.set_accels_for_action("app.settings", &["<Control>comma"]);
        let a = app.clone();
        add_action("quit", Box::new(move || a.quit()));
        app.set_accels_for_action("app.quit", &["<Control>q"]);

        // Sidebar navigation
        let t = self.clone();
        // Rows are activatable (window.blp): a click or Enter emits row-activated. Selection alone
        // (e.g. keyboard arrows, or navigate() highlighting the row) doesn't navigate.
        ui.sidebar_list.connect_row_activated(move |_, row| {
            t.navigate(row.widget_name().as_str());
        });
        // Library playlists listed under "Your Playlists": the row's name is the playlist id.
        let t = self.clone();
        ui.sidebar_playlists.connect_row_activated(move |_, row| {
            t.open_sidebar_playlist(row.widget_name().as_str());
        });

        // Right-side panels (toggled from the play bar): fill them as they open.
        let t = self.clone();
        ui.queue_split.connect_show_sidebar_notify(move |s| {
            if s.shows_sidebar() {
                t.refresh_queue();
            }
        });
        let t = self.clone();
        ui.lyrics_split.connect_show_sidebar_notify(move |s| {
            if s.shows_sidebar() {
                t.cur_line.set(None);
                // after the panel has been allocated, so the current line can be scrolled to
                let t2 = t.clone();
                glib::idle_add_local_once(move || t2.update_lyric_line(t2.position.get()));
            }
        });

        // Now playing (art + title) opens the song's album.
        let t = self.clone();
        ui.now_button.connect_clicked(move |_| t.open_current_album());
        // "Library" heading above the first library row.
        ui.sidebar_list.set_header_func(|row, _| {
            if row.widget_name() == "recently-added" {
                let l = gtk::Label::builder()
                    .label("Library")
                    .xalign(0.0)
                    .margin_start(12)
                    .margin_top(12)
                    .margin_bottom(3)
                    .css_classes(["heading", "dim-label"])
                    .build();
                row.set_header(Some(&l));
            } else {
                row.set_header(None::<&gtk::Widget>);
            }
        });
        let t = self.clone();
        ui.back_button.connect_clicked(move |_| t.go_back());

        let t = self.clone();
        ui.account_button.connect_clicked(move |_| t.authorize());
        let t = self.clone();
        ui.status_button.connect_clicked(move |_| match t.status_action.get() {
            StatusAction::SignIn => t.authorize(),
            StatusAction::Settings => t.navigate("settings"),
            StatusAction::Restart => t.start_engine(),
            StatusAction::None => {}
        });
        let t = self.clone();
        ui.status_alt_button.connect_clicked(move |_| t.navigate("settings"));

        // Search
        let t = self.clone();
        ui.search_entry.connect_search_changed(move |e| {
            let q = e.text().to_string();
            if q.trim().chars().count() >= 2 {
                t.search(q);
            } else if q.trim().is_empty() {
                t.show_search_history();
            }
        });
        let t = self.clone();
        ui.search_entry.connect_activate(move |e| {
            let q = e.text().to_string();
            t.remember_search(&q);
            if q.trim().chars().count() >= 2 {
                t.search(q);
            }
        });

        // List page
        let t = self.clone();
        ui.list_play.connect_clicked(move |_| t.play_list_ctx(0, false));
        let t = self.clone();
        ui.list_shuffle.connect_clicked(move |_| t.play_list_ctx(0, true));
        self.connect_list_actions();
        let t = self.clone();
        ui.queue_clear.connect_clicked(move |_| t.queue_edit(json!({"cmd": "clearQueue"})));
        let t = self.clone();
        ui.list_more.connect_clicked(move |_| t.list_load_more());
        let t = self.clone();
        ui.grid_more.connect_clicked(move |_| t.grid_load_more());

        // Transport
        let e = self.engine.clone();
        ui.play_button.connect_clicked(move |_| e.send(json!({"cmd": "toggle"})));
        let e = self.engine.clone();
        ui.next_button.connect_clicked(move |_| e.send(json!({"cmd": "next"})));
        let e = self.engine.clone();
        ui.prev_button.connect_clicked(move |_| e.send(json!({"cmd": "previous"})));
        let t = self.clone();
        ui.shuffle_button.connect_toggled(move |b| {
            t.engine.send(json!({"cmd": "setShuffle", "on": b.is_active()}));
            if let Some(m) = t.mpris.borrow().as_ref() {
                m.set_shuffle(b.is_active());
            }
        });
        let t = self.clone();
        ui.repeat_button.connect_clicked(move |_| t.set_repeat_mode((t.repeat.get() + 1) % 3));
        let e = self.engine.clone();
        ui.seek_scale.connect_change_value(move |_, _, v| {
            e.send(json!({"cmd": "seek", "position": v}));
            glib::Propagation::Proceed
        });
        let e = self.engine.clone();
        ui.volume_adj.connect_value_changed(move |a| e.send(json!({"cmd": "volume", "value": a.value()})));

        // Autoplay mode (player bar dropdown + settings combo stay in sync)
        let t = self.clone();
        ui.autoplay_dropdown.connect_selected_notify(move |d| t.set_autoplay_mode(d.selected()));

        // Audio quality applies (and saves) immediately, like autoplay.
        let t = self.clone();
        ui.set_quality.connect_selected_notify(move |r| t.set_quality(r.selected()));
        let t = self.clone();
        ui.set_crossfade.connect_value_notify(move |r| t.set_crossfade(r.value()));

        // Settings
        let t = self.clone();
        ui.set_save.connect_clicked(move |_| t.save_settings());
    }

    fn set_quality(self: &Rc<Self>, idx: u32) {
        let q = if idx == quality_index(Quality::Standard) { Quality::Standard } else { Quality::High };
        {
            let mut c = self.cfg.borrow_mut();
            if c.playback.quality == q {
                return;
            }
            c.playback.quality = q;
            if let Err(e) = c.save() {
                drop(c);
                self.toast(&format!("Couldn't save settings: {e}"));
            }
        }
        if self.engine_ready.get() && !self.needs_token.get() {
            self.engine.send(json!({"cmd": "setQuality", "quality": q.as_str()}));
        }
    }

    fn set_crossfade(self: &Rc<Self>, secs: f64) {
        let secs = secs.clamp(0.0, amlite::config::MAX_CROSSFADE).round();
        {
            let mut c = self.cfg.borrow_mut();
            if (c.playback.crossfade - secs).abs() < 0.01 {
                return;
            }
            c.playback.crossfade = secs;
            if let Err(e) = c.save() {
                drop(c);
                self.toast(&format!("Couldn't save settings: {e}"));
            }
        }
        if self.engine_ready.get() && !self.needs_token.get() {
            self.engine.send(json!({"cmd": "setCrossfade", "seconds": secs}));
        }
    }

    fn set_autoplay_mode(self: &Rc<Self>, idx: u32) {
        let mode = autoplay_from(idx);
        {
            let mut c = self.cfg.borrow_mut();
            if c.playback.autoplay == mode {
                return;
            }
            c.playback.autoplay = mode;
            let _ = c.save();
        }
        if self.ui.autoplay_dropdown.selected() != idx {
            self.ui.autoplay_dropdown.set_selected(idx);
        }
        if self.ui.set_autoplay.selected() != idx {
            self.ui.set_autoplay.set_selected(idx);
        }
        self.apply_autoplay();
    }

    fn apply_autoplay(self: &Rc<Self>) {
        let mode = self.cfg.borrow().playback.autoplay;
        if self.engine_ready.get() && !self.needs_token.get() {
            self.engine.send(json!({"cmd": "setAutoplay", "on": mode == Autoplay::Apple}));
        }
        self.ui.queue_mode_label.set_label(match mode {
            Autoplay::Apple => "Autoplay: Apple Music station continues after the queue",
            Autoplay::Mix => "Autoplay: amlite Mix picks the next songs from your taste and similar artists",
            Autoplay::Off => "Autoplay off",
        });
        if mode == Autoplay::Mix {
            crate::autoplay::maybe_fill(self);
        }
    }

    /// "Sign in with Apple": get a developer token if needed (restarting the engine with it),
    /// then open Apple's sign-in window. Survives engine restarts via `signin_pending`.
    pub fn authorize(self: &Rc<Self>) {
        self.signin_pending.set(true);
        if self.engine_ready.get() {
            self.continue_signin();
        } else {
            self.start_engine();
        }
    }

    fn signin_failed(&self, msg: &str) {
        self.signin_pending.set(false);
        self.show_signin_page();
        self.ui.status_page.set_description(Some(&format!("Sign-in didn't finish: {msg}")));
    }

    fn continue_signin(self: &Rc<Self>) {
        if !self.signin_pending.get() {
            return;
        }
        let t = self.clone();
        if self.needs_token.get() {
            if !self.cfg.borrow().apple.allow_web_token {
                self.signin_pending.set(false);
                self.show_status(
                    "Developer token needed",
                    "Web-player sign-in is turned off. Add your own MusicKit developer token or .p8 key in Settings.",
                    StatusAction::Settings,
                );
                return;
            }
            self.show_busy("Connecting to Apple Music…", "Getting Apple Music ready (one moment)");
            glib::spawn_future_local(async move {
                match t.engine.request(json!({"cmd": "fetchToken"})).await {
                    Ok(_) => {
                        if t.mock {
                            // the mock "restarts" into a signed-out session
                            *t.engine.mock_args.borrow_mut() = vec!["--unauthorized".into()];
                        }
                        t.start_engine(); // comes back via "ready" → continue_signin
                    }
                    Err(e) => t.signin_failed(&e),
                }
            });
            return;
        }
        self.show_busy(
            "Waiting for Apple sign-in…",
            "Finish signing in with your Apple ID in the Apple window that just opened.",
        );
        glib::spawn_future_local(async move {
            let res = t.engine.request(json!({"cmd": "authorize"})).await;
            t.signin_pending.set(false);
            match res {
                Ok(v) if v["authorized"].as_bool().unwrap_or(false) => {
                    t.toast("Signed in to Apple Music");
                    if t.mock {
                        t.set_authorized(true);
                    } else {
                        // Apple's sign-in page leaves ~100 MB behind in the engine; a fresh
                        // engine reloads the saved session without it.
                        t.authorized.set(false);
                        t.start_engine();
                        t.show_busy("Finishing sign-in…", "Reloading Apple Music with your account");
                    }
                }
                Ok(_) => t.signin_failed("the sign-in window was closed"),
                Err(e) => t.signin_failed(&e),
            }
        });
    }

    fn set_authorized(self: &Rc<Self>, yes: bool) {
        let changed = self.authorized.get() != yes;
        self.authorized.set(yes);
        self.ui.account_button.set_visible(!yes);
        if yes {
            if changed {
                self.load_sidebar_playlists();
            }
            if changed || self.ui.stack.visible_child_name().as_deref() == Some("status") {
                self.navigate("foryou");
                // not the user's doing: a small window still starts as the player
                self.browsing.set(false);
            }
            self.relayout();
        } else {
            self.ui.sidebar_playlists.remove_all();
            self.ui.sidebar_playlists_header.set_visible(false);
            self.mpris_playlists.borrow_mut().clear();
            if let Some(m) = self.mpris.borrow().as_ref() {
                m.set_playlists(Vec::new());
                m.set_active_playlist(None);
            }
            if !self.signin_pending.get() {
                self.show_signin_page();
            }
        }
    }

    // ───────────────────────────── engine events ─────────────────────────────

    fn handle_event(self: &Rc<Self>, ev: Value) {
        let kind = ev["event"].as_str().unwrap_or("");
        match kind {
            "ready" => {
                *self.storefront.borrow_mut() = ev["storefront"].as_str().unwrap_or("us").to_string();
                self.engine_ready.set(true);
                self.needs_token.set(ev["needsToken"].as_bool().unwrap_or(false));
                let idx = autoplay_index(self.cfg.borrow().playback.autoplay);
                self.ui.autoplay_dropdown.set_selected(idx);
                if !self.needs_token.get() {
                    self.apply_autoplay();
                    // The engine reads [playback].quality at start; resend if it changed since.
                    let q = self.cfg.borrow().playback.quality;
                    if ev["quality"].as_str().is_some_and(|s| s != q.as_str()) {
                        self.engine.send(json!({"cmd": "setQuality", "quality": q.as_str()}));
                    }
                    let cf = self.cfg.borrow().playback.crossfade_secs();
                    if ev["crossfade"].as_f64().is_none_or(|v| (v - cf).abs() > 0.01) {
                        self.engine.send(json!({"cmd": "setCrossfade", "seconds": cf}));
                    }
                    self.send_stop_after_current(); // a restarted engine must still know
                }
                let authorized = ev["authorized"].as_bool().unwrap_or(false);
                if !self.needs_token.get() {
                    self.engine.send(json!({"cmd": "volume", "value": self.ui.volume_adj.value()}));
                }
                if authorized {
                    self.signin_pending.set(false);
                }
                self.set_authorized(authorized);
                if authorized {
                    self.maybe_restore_session();
                }
                if self.signin_pending.get() {
                    self.continue_signin();
                }
            }
            "auth" => self.set_authorized(ev["authorized"].as_bool().unwrap_or(false)),
            "state" => {
                let st = ev["state"].as_str().unwrap_or("");
                let playing = st == "playing";
                self.playing.set(playing);
                if let Some(np) = self.np() {
                    np.set_playing(playing);
                }
                self.ui.play_button.set_icon_name(if playing {
                    "media-playback-pause-symbolic"
                } else {
                    "media-playback-start-symbolic"
                });
                if let Some(m) = self.mpris.borrow().as_ref() {
                    // Transient states (loading/waiting/seeking/stalled/ended between
                    // tracks) keep the last MPRIS status instead of flickering to Paused.
                    match st {
                        "playing" => m.set_playing(true),
                        "paused" => m.set_playing(false),
                        "stopped" | "completed" | "none" => m.set_stopped(),
                        _ => {}
                    }
                }
                if matches!(st, "stopped" | "completed" | "none") {
                    self.tray.clear();
                }
                if let Some(t) = self.current.borrow().clone() {
                    self.integ.send(IntegMsg::State { track: t, position: self.position.get(), playing });
                }
            }
            "time" => self.on_time(ev["position"].as_f64().unwrap_or(0.0), ev["duration"].as_f64().unwrap_or(0.0)),
            "item" => self.on_item(if ev["item"].is_object() { Some(TrackInfo::from_item(&ev["item"])) } else { None }),
            "queue" => {
                self.queue_pos.set(ev["position"].as_i64().unwrap_or(-1));
                self.queue_len.set(ev["length"].as_i64().unwrap_or(0));
                if self.queue_visible() {
                    self.refresh_queue();
                }
                self.sync_mpris_queue();
                crate::autoplay::maybe_fill(self);
            }
            "volume" => {
                let v = ev["value"].as_f64().unwrap_or(1.0);
                if (self.ui.volume_adj.value() - v).abs() > 0.01 {
                    self.ui.volume_adj.set_value(v);
                }
                if let Some(m) = self.mpris.borrow().as_ref() {
                    m.set_volume(v);
                }
            }
            "error" => {
                let msg = ev["message"].as_str().unwrap_or("error");
                if ev["fatal"].as_bool().unwrap_or(false) {
                    self.engine_ready.set(false);
                    self.signin_pending.set(false);
                    if ev["code"].as_str() == Some("token_rejected") {
                        // Engine dropped the stale token; signing in again restarts it and fetches a new one.
                        self.authorized.set(false);
                        self.show_signin_page();
                        self.ui.status_page.set_description(Some(msg));
                    } else {
                        self.show_status("Can't start playback engine", msg, StatusAction::Restart);
                    }
                } else {
                    self.toast(msg);
                }
            }
            "exited" => {
                self.engine_ready.set(false);
                if self.ui.stack.visible_child_name().as_deref() != Some("status") {
                    self.toast("Playback engine stopped — use Menu → Restart engine");
                }
            }
            "log" => eprintln!("[engine] {}", ev["message"].as_str().unwrap_or("")),
            _ => {}
        }
    }

    fn on_time(self: &Rc<Self>, pos: f64, dur: f64) {
        let last = self.position.get();
        let delta = pos - last;
        if self.playing.get() && delta > 0.0 && delta < 2.0 {
            self.played_secs.set(self.played_secs.get() + delta);
        }
        self.position.set(pos);
        if dur > 0.0 {
            self.duration.set(dur);
            if (self.ui.seek_adj.upper() - dur).abs() > 0.5 {
                self.ui.seek_adj.set_upper(dur);
            }
        }
        self.ui.seek_adj.set_value(pos);
        self.ui.pos_label.set_label(&fmt_time(pos));
        self.ui.dur_label.set_label(&fmt_time(self.duration.get()));
        if let Some(m) = self.mpris.borrow().as_ref() {
            // Emits Seeked on jumps > 2 s (seeks, repeat-one restarts, engine resyncs).
            m.set_position_us((pos * 1e6) as i64);
        }
        self.update_lyric_line(pos);
        if let Some(np) = self.np() {
            np.set_time(pos, self.duration.get());
            np.set_lyric_pos((pos.max(0.0) * 1000.0) as u64);
        }
        if self.playing.get() && unix_now().saturating_sub(self.session_saved_at.get()) >= 15 {
            self.save_session();
        }
        self.tray.update(self.lyrics.borrow().as_ref(), (pos.max(0.0) * 1000.0) as u64, self.playing.get());

        // Last.fm scrobble once the rule is met.
        if !self.scrobbled.get()
            && let Some(t) = self.current.borrow().as_ref() {
                let d = if dur > 0.0 { dur } else { t.duration_ms as f64 / 1000.0 };
                if amlite::lastfm::should_scrobble(d, self.played_secs.get()) {
                    self.scrobbled.set(true);
                    self.integ.send(IntegMsg::Scrobble(t.clone(), self.started_unix.get() as i64));
                }
            }
    }

    fn finish_track_accounting(&self) {
        let Some(prev) = self.current.borrow().clone() else { return };
        let played = self.played_secs.get();
        let dur = (prev.duration_ms as f64 / 1000.0).max(self.duration.get());
        let mut h = self.history.borrow_mut();
        if played >= 30.0 || (dur > 0.0 && played >= dur * 0.5) {
            h.record_play(&prev, played, dur > 0.0 && played >= dur * 0.85);
        } else if played > 0.5 {
            h.record_skip(&prev, played);
        }
        if !self.mock {
            let _ = h.save();
        }
    }

    fn on_item(self: &Rc<Self>, item: Option<TrackInfo>) {
        if item.as_ref().map(|t| &t.id) == self.current.borrow().as_ref().map(|t| &t.id) {
            // Same track re-reported (e.g. a library song once its catalog album/artist ids are
            // known): keep the richer ids, nothing else changes.
            if let (Some(new), Some(cur)) = (item, self.current.borrow_mut().as_mut()) {
                if !new.album_id.is_empty() {
                    cur.album_id = new.album_id;
                }
                if !new.artist_id.is_empty() {
                    cur.artist_id = new.artist_id;
                }
            }
            return;
        }
        let had_track = self.current.borrow().is_some();
        self.finish_track_accounting();
        self.played_secs.set(0.0);
        self.scrobbled.set(false);
        self.started_unix.set(unix_now());
        self.position.set(0.0);
        *self.current.borrow_mut() = item.clone();
        // The old track's line must not linger on the panel.
        self.tray.clear();
        if let Some(np) = self.np() {
            np.set_track(item.as_ref());
        }
        if let Some(c) = self.compact.borrow().as_ref() {
            c.set_track(item.as_ref());
        }

        match &item {
            Some(t) => {
                self.ui.now_title.set_label(&t.name);
                self.ui.now_artist.set_label(&if t.album.is_empty() {
                    t.artist.clone()
                } else {
                    format!("{} — {}", t.artist, t.album)
                });
                art::load(&self.ui.now_art, &art::sized(&t.artwork_url, 128));
                self.duration.set(t.duration_ms as f64 / 1000.0);
                self.ui.seek_adj.set_upper(self.duration.get().max(1.0));
                self.ui.window.set_title(Some(&format!("{} — {}", t.name, t.artist)));
                if let Some(m) = self.mpris.borrow().as_ref() {
                    m.set_track(t);
                }
                self.update_mpris_stats(t.clone());
                self.integ.send(IntegMsg::Track(t.clone()));
                self.load_lyrics(t.clone());
                self.update_accent(Some(t));
                self.cache_session_queue();
                if had_track && self.sleep_end_of_song.get() {
                    self.sleep_fired();
                }
            }
            None => {
                self.ui.now_title.set_label("Not playing");
                self.ui.now_artist.set_label("");
                art::load(&self.ui.now_art, "");
                self.ui.window.set_title(Some("amlite"));
                self.integ.send(IntegMsg::Clear);
                if let Some(m) = self.mpris.borrow().as_ref() {
                    m.clear();
                }
                *self.lyrics.borrow_mut() = None;
                self.render_lyrics();
                self.update_accent(None);
            }
        }
        if self.queue_visible() {
            self.refresh_queue();
        }
    }

    // ───────────────────────────── lyrics ─────────────────────────────

    fn load_lyrics(self: &Rc<Self>, t: TrackInfo) {
        *self.lyrics.borrow_mut() = None;
        self.render_lyrics();
        let this = self.clone();
        glib::spawn_future_local(async move {
            let mut found: Option<Lyrics> = None;
            if !t.id.is_empty() && !t.id.starts_with("i.") {
                let path = format!("/v1/catalog/{{{{storefrontId}}}}/songs/{}/lyrics", t.id);
                if let Ok(v) = this.engine.api(&path, json!({})).await
                    && let Some(ttml) = v.pointer("/data/0/attributes/ttml").and_then(Value::as_str) {
                        found = Some(lyrics::parse_ttml(ttml)).filter(|l| !l.lines.is_empty());
                    }
            }
            if found.is_none() {
                let (a, n, al, d) = (t.artist.clone(), t.name.clone(), t.album.clone(), t.duration_ms as f64 / 1000.0);
                found = gio::spawn_blocking(move || lyrics::fetch_lrclib(&a, &n, &al, d))
                    .await
                    .ok()
                    .flatten();
            }
            // Drop if the track changed meanwhile.
            if this.current.borrow().as_ref().map(|c| c.id.as_str()) != Some(t.id.as_str()) {
                return;
            }
            if let Some(m) = this.mpris.borrow().as_ref() {
                let text = found.as_ref().filter(|l| !l.is_empty()).map(Lyrics::to_lrc);
                m.set_lyrics_text(text.as_deref());
            }
            *this.lyrics.borrow_mut() = found;
            this.render_lyrics();
        });
    }

    fn render_lyrics(self: &Rc<Self>) {
        if let Some(np) = self.np() {
            np.set_lyrics(self.lyrics.borrow().as_ref());
        }
        clear_box(&self.ui.lyrics_box);
        self.lyric_labels.borrow_mut().clear();
        self.cur_line.set(None);
        let lyr = self.lyrics.borrow();
        self.set_compact_lyric(match lyr.as_ref() {
            Some(l) if l.synced => "♪",
            Some(_) => "Lyrics aren't synced",
            None if self.current.borrow().is_some() => "No lyrics for this song",
            None => "",
        });
        let Some(l) = lyr.as_ref() else {
            let lbl = gtk::Label::new(Some(if self.current.borrow().is_some() {
                "No lyrics for this song"
            } else {
                "Nothing playing"
            }));
            lbl.add_css_class("dim-label");
            lbl.add_css_class("title-2");
            self.ui.lyrics_box.append(&lbl);
            return;
        };
        for line in &l.lines {
            let lbl = gtk::Label::new(Some(&line.text));
            lbl.set_wrap(true);
            lbl.set_xalign(0.0);
            lbl.add_css_class("lyric");
            if !l.synced {
                lbl.add_css_class("unsynced");
            }
            if l.synced {
                let e = self.engine.clone();
                let start = line.start_ms as f64 / 1000.0;
                let click = gtk::GestureClick::new();
                click.connect_released(move |_, _, _, _| e.send(json!({"cmd": "seek", "position": start})));
                lbl.add_controller(click);
                lbl.set_cursor_from_name(Some("pointer"));
            }
            self.ui.lyrics_box.append(&lbl);
            self.lyric_labels.borrow_mut().push(lbl);
        }
    }

    fn update_lyric_line(&self, pos: f64) {
        let lyr = self.lyrics.borrow();
        let Some(l) = lyr.as_ref().filter(|l| l.synced) else { return };
        let idx = l.line_at((pos * 1000.0) as u64);
        if idx == self.cur_line.get() {
            return;
        }
        let labels = self.lyric_labels.borrow();
        if let Some(old) = self.cur_line.get().and_then(|i| labels.get(i)) {
            old.remove_css_class("current");
        }
        self.cur_line.set(idx);
        self.set_compact_lyric(idx.map(|i| l.lines[i].text.trim()).filter(|s| !s.is_empty()).unwrap_or("♪"));
        if let Some(lbl) = idx.and_then(|i| labels.get(i)) {
            lbl.add_css_class("current");
            if self.ui.lyrics_split.shows_sidebar()
                && let Some(p) = lbl.compute_point(&self.ui.lyrics_box, &gtk::graphene::Point::new(0.0, 0.0)) {
                    let adj = self.ui.lyrics_scroll.vadjustment();
                    let target = p.y() as f64 - adj.page_size() * 0.35;
                    adj.set_value(target.clamp(0.0, (adj.upper() - adj.page_size()).max(0.0)));
                }
        }
    }

    // ───────────────────────────── layout ─────────────────────────────

    fn connect_layout(self: &Rc<Self>) {
        let ui = &self.ui;
        let compact = Rc::new(compact::Compact::new(self));
        if let Some(np) = self.np() {
            np.add_base(&compact.view, "compact");
        }
        *self.compact.borrow_mut() = Some(compact);

        // An empty widget under everything reports the window's real size, whatever the views
        // above it would like to be.
        let probe = gtk::DrawingArea::new();
        let t = self.clone();
        probe.connect_resize(move |_, w, h| {
            t.size.set((w, h));
            let t = t.clone();
            // not while GTK is still allocating
            glib::idle_add_local_once(move || t.relayout());
        });
        let root = gtk::Overlay::builder().child(&probe).build();
        ui.window.set_content(None::<&gtk::Widget>);
        root.add_overlay(&ui.toasts);
        ui.window.set_content(Some(&root));

        for (toggle, other) in [(&ui.lyrics_toggle, &ui.queue_toggle), (&ui.queue_toggle, &ui.lyrics_toggle)] {
            let (t, other) = (self.clone(), other.clone());
            toggle.connect_toggled(move |b| {
                let (w, h) = t.size.get();
                if b.is_active() && layout::layout(w, h, 0).one_panel {
                    other.set_active(false);
                }
                t.relayout();
            });
        }
        // Sign-in and engine errors live in the browser view.
        let t = self.clone();
        ui.stack.connect_visible_child_notify(move |_| t.relayout());

        for (name, browsing) in [("library", true), ("player", false)] {
            let action = gio::SimpleAction::new(name, None);
            let t = self.clone();
            action.connect_activate(move |_, _| {
                t.browsing.set(browsing);
                if browsing {
                    t.ui.split.set_show_content(false);
                }
                t.relayout();
            });
            ui.window.add_action(&action);
        }
    }

    fn browse(self: &Rc<Self>) {
        let (w, h) = self.size.get();
        if w > 0 && layout::layout(w, h, 0).small && !self.browsing.replace(true) {
            self.relayout();
        }
    }

    fn relayout(self: &Rc<Self>) {
        let (w, h) = self.size.get();
        let ui = &self.ui;
        if w == 0 {
            return;
        }
        self.fit_panels(layout::layout(w, h, 0).room());
        let open = self.open_panels();
        let l = layout::layout(w, h, open);
        if !l.small {
            self.browsing.set(false);
        }

        if l.nav_collapsed && !ui.split.is_collapsed() {
            ui.split.set_show_content(true);
        }
        ui.split.set_collapsed(l.nav_collapsed);
        for (split, wide) in [(&ui.lyrics_split, 440.0), (&ui.queue_split, 380.0)] {
            split.set_collapsed(l.panels_overlay);
            split.set_max_sidebar_width(if open == 2 { 320.0 } else { wide });
        }

        // Play bar: drop the least needed controls first.
        ui.autoplay_dropdown.set_visible(w >= 1100);
        ui.volume_box.set_visible(w >= 980);
        ui.np_button.set_visible(w >= 760);
        ui.mini_button.set_visible(w >= 760);
        ui.now_button.set_width_request(if w >= 760 { 180 } else { -1 });
        ui.now_title.set_max_width_chars(if w >= 900 { 28 } else { 16 });
        ui.now_artist.set_max_width_chars(if w >= 900 { 32 } else { 18 });
        ui.lyrics_toggle.set_visible(!l.small);
        ui.queue_toggle.set_visible(!l.small);
        ui.shuffle_button.set_visible(w >= 520);
        ui.repeat_button.set_visible(w >= 520);
        ui.seek_box.set_visible(w >= 520);
        if let Some(text) = ui.now_title.parent() {
            text.set_visible(w >= 520);
        }
        ui.compact_button.set_visible(l.small);

        let compact = self.compact.borrow().clone();
        let Some(c) = compact else { return };
        c.set_height(h);
        let player = l.small
            && !self.browsing.get()
            && self.authorized.get()
            && ui.stack.visible_child_name().as_deref() != Some("status");
        if let Some(np) = self.np() {
            let was = c.view.is_child_visible();
            np.set_base(if player { "compact" } else { "main" });
            if player && !was {
                self.refresh_queue();
            }
        }
    }

    fn open_panels(&self) -> i32 {
        i32::from(self.ui.lyrics_toggle.is_active()) + i32::from(self.ui.queue_toggle.is_active())
    }

    /// Close panels that no longer fit, and reopen them once the window has grown again.
    fn fit_panels(&self, room: i32) {
        let grew = room > self.panel_room.replace(room);
        let (lyrics, queue) = (&self.ui.lyrics_toggle, &self.ui.queue_toggle);
        // `parked` is updated first: toggling re-enters the layout.
        for (toggle, is_queue) in [(queue, true), (lyrics, false)] {
            if self.open_panels() > room && toggle.is_active() {
                let (l, q) = self.parked.get();
                self.parked.set((l || !is_queue, q || is_queue));
                toggle.set_active(false);
            }
        }
        if !grew {
            return;
        }
        for (toggle, is_queue) in [(lyrics, false), (queue, true)] {
            let (l, q) = self.parked.get();
            if self.open_panels() < room && if is_queue { q } else { l } {
                self.parked.set((l && is_queue, q && !is_queue));
                toggle.set_active(true);
            }
        }
    }

    fn queue_visible(&self) -> bool {
        self.ui.queue_split.shows_sidebar() || self.compact.borrow().as_ref().is_some_and(|c| c.view.is_child_visible())
    }

    fn set_compact_lyric(&self, text: &str) {
        if let Some(c) = self.compact.borrow().as_ref() {
            c.lyric.set_label(text);
        }
    }

    // ───────────────────────────── navigation ─────────────────────────────

    pub fn navigate(self: &Rc<Self>, page: &str) {
        // Queue and lyrics are side panels, not pages: (re)open the panel and stay put.
        match page {
            "queue" => return self.ui.queue_toggle.set_active(true),
            "lyrics" => return self.ui.lyrics_toggle.set_active(true),
            _ => {}
        }
        // Going to a page from the small player means leaving it.
        self.browse();
        self.ui.sidebar_playlists.unselect_all();
        self.nav_back.borrow_mut().clear();
        self.ui.back_button.set_visible(false);
        self.ui.account_button.set_visible(!self.authorized.get() && !self.signin_pending.get());
        let mut i = 0;
        while let Some(row) = self.ui.sidebar_list.row_at_index(i) {
            if row.widget_name() == page {
                if self.ui.sidebar_list.selected_row().as_ref() != Some(&row) {
                    self.ui.sidebar_list.select_row(Some(&row));
                }
                break;
            }
            i += 1;
        }
        // Collapsed (narrow) layout: show the page, not the sidebar.
        self.ui.split.set_show_content(true);
        self.show_page(page);
    }

    /// Show a top-level (sidebar) page without touching the back history.
    fn show_page(self: &Rc<Self>, page: &str) {
        let p = page.to_string();
        self.set_route(move |a| a.show_page(&p));
        let title = match page {
            "search" => "Search",
            "explore" => "Explore",
            "curated" => "Apple Music Playlists",
            "radio" => "Radio",
            "foryou" => "For You",
            "recent" => "Recently Played",
            "recently-added" => "Recently Added",
            "songs" => "Songs",
            "albums" => "Albums",
            "playlists" => "Playlists",
            "settings" => "Settings",
            _ => "amlite",
        };
        self.ui.content_page.set_title(title);
        let needs_auth = page != "settings";
        if needs_auth && !self.authorized.get() {
            self.set_authorized(false);
            return;
        }
        match page {
            "search" => {
                self.ui.stack.set_visible_child_name("search");
                self.ui.search_entry.grab_focus();
                if self.ui.search_entry.text().trim().is_empty() {
                    self.show_search_history();
                }
            }
            "foryou" => self.open_for_you(),
            "explore" => self.open_explore(None),
            "curated" => self.open_curated(),
            "radio" => self.open_radio(),
            "recent" => self.open_songs_list(
                "Recently Played",
                "/v1/me/recent/played/tracks",
                json!({"limit": 30, "types": "songs,library-songs"}),
            ),
            "recently-added" => self.open_grid(
                "Recently Added",
                "/v1/me/library/recently-added",
                json!({"limit": 25}),
            ),
            "songs" => self.open_songs_list("Songs", "/v1/me/library/songs", json!({"limit": 100})),
            "albums" => self.open_grid("Albums", "/v1/me/library/albums", json!({"limit": 100})),
            "playlists" => {
                self.open_grid("Playlists", "/v1/me/library/playlists", json!({"limit": 100}))
            }
            "settings" => {
                self.load_settings_into_form();
                self.ui.stack.set_visible_child_name("settings");
            }
            _ => {}
        }
    }

    /// The page being shown is re-opened by `f` (when the user comes back to it).
    fn set_route(&self, f: impl Fn(&Rc<App>) + 'static) {
        *self.route.borrow_mut() = Some(Rc::new(f));
    }

    /// Remember the current page so the back button can return to it.
    fn push_nav(&self) {
        if self.ui.stack.visible_child_name().as_deref() == Some("search") {
            self.remember_search(&self.ui.search_entry.text());
        }
        if let Some(r) = self.route.borrow().clone() {
            self.nav_back.borrow_mut().push(r);
            self.ui.back_button.set_visible(true);
        }
    }

    pub fn go_back(self: &Rc<Self>) {
        let prev = self.nav_back.borrow_mut().pop();
        if let Some(r) = prev {
            r(self);
        }
        self.ui.back_button.set_visible(!self.nav_back.borrow().is_empty());
    }

    // ───────────────────────────── rows & cards ─────────────────────────────

    fn track_row(self: &Rc<Self>, t: &TrackInfo, on_activate: impl Fn() + 'static) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(&t.name))
            .subtitle(glib::markup_escape_text(&if t.album.is_empty() {
                t.artist.clone()
            } else {
                format!("{} · {}", t.artist, t.album)
            }))
            .title_lines(1)
            .subtitle_lines(1)
            .activatable(true)
            .build();
        let pic = gtk::Image::builder()
            .pixel_size(40)
            .overflow(gtk::Overflow::Hidden)
            .valign(gtk::Align::Center)
            .css_classes(["art"])
            .build();
        art::load(&pic, &art::sized(&t.artwork_url, 80));
        row.add_prefix(&pic);
        if t.duration_ms > 0 {
            let d = gtk::Label::new(Some(&fmt_time(t.duration_ms as f64 / 1000.0)));
            d.add_css_class("time-label");
            row.add_suffix(&d);
        }
        let mb = self.song_menu_button(t);
        row.add_suffix(&mb);
        row.connect_activated(move |_| on_activate());
        row
    }

    /// Card for an album / playlist / station / artist resource: square artwork with the
    /// title and subtitle under it. Clicking opens it; the round button that appears over the
    /// artwork on hover (or keyboard focus) plays it.
    ///
    /// Returned as a non-focusable `FlowBoxChild`, so focus and clicks go straight to the card's
    /// own buttons instead of the FlowBox child wrapper.
    fn card(self: &Rc<Self>, r: &Value, caption: Option<&str>) -> gtk::FlowBoxChild {
        const ART: i32 = 160;
        const PAD: i32 = 6; // .card-open padding (style.css)
        const PLAY: i32 = 40;
        let a = &r["attributes"];
        let name = a["name"].as_str().unwrap_or("Untitled").to_string();
        let sub = caption
            .map(String::from)
            .or_else(|| a["artistName"].as_str().map(String::from))
            .or_else(|| a["curatorName"].as_str().map(String::from))
            .unwrap_or_default();
        let art_url = a.pointer("/artwork/url").and_then(Value::as_str).unwrap_or("");

        // Artwork: a fixed square placeholder measures the size; the picture is overlaid on it
        // (so its natural size can't stretch the card) and cover-cropped + clipped to rounded corners.
        let art_box = gtk::Overlay::builder().halign(gtk::Align::Start).build();
        let spacer = gtk::Box::builder().width_request(ART).height_request(ART).build();
        art_box.set_child(Some(&spacer));
        let pic = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Cover)
            .can_shrink(true)
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["card-art"])
            .build();
        art::load_picture(&pic, &art::sized(art_url, 320));
        art_box.add_overlay(&pic);

        // Labels are as wide as the artwork, never wider (max-width-chars 1 = no natural width).
        let title = gtk::Label::builder()
            .label(&name)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .lines(2)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(1)
            .width_request(ART)
            .css_classes(["card-title"])
            .build();
        let subtitle = gtk::Label::builder()
            .label(&sub)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(1)
            .width_request(ART)
            .css_classes(["track-sub"])
            .build();
        let vbox = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(4).build();
        vbox.append(&art_box);
        vbox.append(&title);
        vbox.append(&subtitle);
        let open = gtk::Button::builder()
            .child(&vbox)
            .valign(gtk::Align::Start)
            .css_classes(["flat", "card-open"])
            .tooltip_text(&name)
            .build();
        let (t, res) = (self.clone(), r.clone());
        open.connect_clicked(move |_| t.open_resource(&res));

        // Card = overlay so the play button is a sibling of the open button, not nested in it:
        // its click never reaches the open button.
        let card = gtk::Overlay::builder()
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Start)
            .css_classes(["album-card"])
            .build();
        card.set_child(Some(&open));
        card.set_widget_name(r["type"].as_str().unwrap_or("")); // lets the click tour pick cards by type
        if play_kind(r["type"].as_str().unwrap_or("")).is_some() {
            let play = gtk::Button::builder()
                .icon_name("media-playback-start-symbolic")
                .tooltip_text("Play")
                .halign(gtk::Align::Start)
                .valign(gtk::Align::Start)
                .margin_start(PAD + ART - PLAY - 8)
                .margin_top(PAD + ART - PLAY - 8)
                .width_request(PLAY)
                .height_request(PLAY)
                .css_classes(["circular", "suggested-action", "card-play"])
                .build();
            play.update_property(&[gtk::accessible::Property::Label(&format!("Play {name}"))]);
            let (t, res) = (self.clone(), r.clone());
            play.connect_clicked(move |_| t.play_resource(&res));
            card.add_overlay(&play);
        }
        gtk::FlowBoxChild::builder().child(&card).focusable(false).css_classes(["card-child"]).build()
    }

    /// Start playing an album / playlist / station resource right away.
    pub fn play_resource(self: &Rc<Self>, r: &Value) {
        let id = r["id"].as_str().unwrap_or("").to_string();
        let ty = r["type"].as_str().unwrap_or("");
        let name = r.pointer("/attributes/name").and_then(Value::as_str).unwrap_or("").to_string();
        let Some(kind) = play_kind(ty).filter(|_| !id.is_empty()) else {
            return self.toast(&format!("Can't play {ty}"));
        };
        self.toast(&format!("Playing {name}"));
        self.set_mpris_active_playlist((kind == "playlist").then(|| {
            let art = r.pointer("/attributes/artwork/url").and_then(Value::as_str).unwrap_or("");
            let mut p = self.playlist_entry(&id, &name);
            if p.art_url.is_empty() && !art.is_empty() {
                p.art_url = art::sized(art, amlite::mpris::ART_SIZE);
            }
            p
        }));
        let t = self.clone();
        glib::spawn_future_local(async move {
            let cmd = json!({"cmd": "setQueue", "kind": kind, "ids": [id], "shuffle": false});
            if let Err(e) = t.engine.request(cmd).await {
                t.toast(&format!("Couldn't play {name}: {e}"));
            }
        });
    }

    fn open_resource(self: &Rc<Self>, r: &Value) {
        let id = r["id"].as_str().unwrap_or("").to_string();
        let name = r.pointer("/attributes/name").and_then(Value::as_str).unwrap_or("").to_string();
        match r["type"].as_str().unwrap_or("") {
            "albums" => self.open_container("album", &id, false),
            "library-albums" => self.open_container("album", &id, true),
            "playlists" => self.open_container("playlist", &id, false),
            "library-playlists" => self.open_container("playlist", &id, true),
            // A station has no track list to show: opening it plays it.
            "stations" | "songs" | "library-songs" => self.play_resource(r),
            "artists" => self.open_artist(&id, &name),
            other => self.toast(&format!("Can't open “{name}” ({other})")),
        }
    }

    // ───────────────────────────── list page ─────────────────────────────

    fn new_page(&self) -> u64 {
        self.page_gen.set(self.page_gen.get() + 1);
        self.page_gen.get()
    }

    fn reset_list(&self, title: &str, subtitle: &str, art_url: &str) {
        self.new_page();
        self.ui.content_page.set_title(title);
        self.ui.list_title.set_label(title);
        self.ui.list_subtitle.set_label(subtitle);
        self.ui.list_art.set_visible(!art_url.is_empty());
        art::load(&self.ui.list_art, &art::sized(art_url, 320));
        self.ui.list_tracks.remove_all();
        self.ui.list_more.set_visible(false);
        self.ui.list_add.set_visible(false);
        self.ui.list_love.set_visible(false);
        *self.list_resource.borrow_mut() = None;
        self.ui.list_scroll.vadjustment().set_value(0.0);
        self.ui.stack.set_visible_child_name("list");
    }

    fn append_tracks(self: &Rc<Self>, tracks: Vec<TrackInfo>) {
        let start = self.list_ctx.borrow().tracks.len();
        for (i, t) in tracks.iter().enumerate() {
            let idx = start + i;
            let this = self.clone();
            let row = self.track_row(t, move || this.play_list_ctx(idx, false));
            self.ui.list_tracks.append(&row);
        }
        self.list_ctx.borrow_mut().tracks.extend(tracks);
    }

    fn open_songs_list(self: &Rc<Self>, title: &str, path: &str, params: Value) {
        self.reset_list(title, "", "");
        let limit = params["limit"].as_u64().unwrap_or(25) as u32;
        *self.list_ctx.borrow_mut() = ListCtx { kind: "songs".into(), limit, ..Default::default() };
        let (this, path, page) = (self.clone(), path.to_string(), self.page_gen.get());
        glib::spawn_future_local(async move {
            let res = this.engine.api(&path, params).await;
            if this.page_gen.get() != page {
                return;
            }
            match res {
                Ok(v) => this.fill_list_from(&v),
                Err(e) => this.list_failed(&format!("Couldn't load: {e}")),
            }
        });
    }

    /// Show a load error on the list page itself and as a toast.
    fn list_failed(&self, msg: &str) {
        if self.list_ctx.borrow().tracks.is_empty() {
            self.ui.list_subtitle.set_label(msg);
        }
        self.toast(msg);
    }

    fn fill_list_from(self: &Rc<Self>, v: &Value) {
        // Albums/playlists keep music videos: row index must equal the container's queue index.
        let container = self.list_ctx.borrow().kind != "songs";
        let tracks: Vec<TrackInfo> = v["data"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|r| match r["type"].as_str() {
                        Some("songs" | "library-songs") => true,
                        Some("music-videos" | "library-music-videos") => container,
                        _ => false,
                    })
                    .map(TrackInfo::from_resource)
                    .collect()
            })
            .unwrap_or_default();
        self.append_tracks(tracks);
        let next = v["next"].as_str().map(String::from);
        self.ui.list_more.set_visible(next.is_some());
        self.list_ctx.borrow_mut().next = next;
        let n = self.list_ctx.borrow().tracks.len();
        if self.list_ctx.borrow().kind == "songs" {
            self.ui.list_subtitle.set_label(&if n == 0 { "Nothing here yet".to_string() } else { format!("{n} songs") });
        } else if n == 0 {
            self.toast("No playable tracks here");
        }
    }

    fn list_load_more(self: &Rc<Self>) {
        let Some(next) = self.list_ctx.borrow_mut().next.take() else { return };
        self.ui.list_more.set_visible(false);
        let (path, params) = with_limit(split_next(&next), self.list_ctx.borrow().limit);
        let (this, page) = (self.clone(), self.page_gen.get());
        glib::spawn_future_local(async move {
            let res = this.engine.api(&path, params).await;
            if this.page_gen.get() != page {
                return;
            }
            match res {
                Ok(v) => this.fill_list_from(&v),
                Err(e) => {
                    this.toast(&format!("Couldn't load more: {e}"));
                    this.list_ctx.borrow_mut().next = Some(next);
                    this.ui.list_more.set_visible(true);
                }
            }
        });
    }

    fn open_container(self: &Rc<Self>, kind: &str, id: &str, library: bool) {
        self.push_nav();
        self.show_container(kind, id, library);
    }

    fn show_container(self: &Rc<Self>, kind: &str, id: &str, library: bool) {
        let (k, i) = (kind.to_string(), id.to_string());
        self.set_route(move |a| a.show_container(&k, &i, library));
        self.reset_list("Loading…", "", "");
        *self.list_ctx.borrow_mut() = ListCtx { kind: kind.into(), id: id.into(), limit: 100, ..Default::default() };
        let plural = if kind == "album" { "albums" } else { "playlists" };
        let path = if library {
            format!("/v1/me/library/{plural}/{id}")
        } else {
            format!("/v1/catalog/{{{{storefrontId}}}}/{plural}/{id}")
        };
        let this = self.clone();
        let library_tracks = library.then(|| format!("/v1/me/library/{plural}/{id}/tracks"));
        let (kind2, page) = (kind.to_string(), self.page_gen.get());
        glib::spawn_future_local(async move {
            let res = this.engine.api(&path, json!({"include": "tracks"})).await;
            if this.page_gen.get() != page {
                return; // the user went elsewhere meanwhile
            }
            let v = match res {
                Ok(v) => v,
                Err(e) => {
                    this.ui.list_title.set_label("Couldn't open");
                    return this.list_failed(&format!("Couldn't open {kind2}: {e}"));
                }
            };
            let r = &v["data"][0];
            this.update_list_actions(r);
            let a = &r["attributes"];
            let sub = [a["artistName"].as_str(), a["curatorName"].as_str(), a.pointer("/description/short").and_then(Value::as_str)]
                .into_iter()
                .flatten()
                .next()
                .unwrap_or("")
                .to_string();
            let name = a["name"].as_str().unwrap_or("");
            this.ui.list_title.set_label(name);
            this.ui.content_page.set_title(name);
            this.ui.list_subtitle.set_label(&sub);
            let art_url = a.pointer("/artwork/url").and_then(Value::as_str).unwrap_or("");
            this.ui.list_art.set_visible(!art_url.is_empty());
            art::load(&this.ui.list_art, &art::sized(art_url, 320));
            if let Some(tp) = library_tracks {
                let res = this.engine.api(&tp, json!({"limit": 100})).await;
                if this.page_gen.get() != page {
                    return;
                }
                match res {
                    Ok(tv) => this.fill_list_from(&tv),
                    Err(e) => this.list_failed(&format!("Couldn't load tracks: {e}")),
                }
            } else if let Some(rel) = r.pointer("/relationships/tracks") {
                this.fill_list_from(rel);
            } else {
                this.list_failed("Apple Music returned no tracks for this");
            }
        });
    }

    pub fn play_list_ctx(self: &Rc<Self>, index: usize, shuffle: bool) {
        let ctx = self.list_ctx.borrow().clone();
        if ctx.tracks.is_empty() {
            return self.toast("Nothing to play yet");
        }
        self.ui.shuffle_button.set_active(shuffle);
        self.set_mpris_active_playlist(
            (ctx.kind == "playlist").then(|| self.playlist_entry(&ctx.id, &self.ui.list_title.label())),
        );
        let cmd = if ctx.kind == "album" || ctx.kind == "playlist" {
            json!({"cmd": "setQueue", "kind": ctx.kind, "ids": [ctx.id], "startIndex": index, "shuffle": shuffle})
        } else {
            // Cap the queue around the chosen song to keep MusicKit snappy.
            let lo = index.saturating_sub(50);
            let hi = (index + 150).min(ctx.tracks.len());
            let ids: Vec<&str> = ctx.tracks[lo..hi].iter().map(|t| t.id.as_str()).collect();
            json!({"cmd": "setQueue", "kind": "songs", "ids": ids, "startIndex": index - lo, "shuffle": shuffle})
        };
        self.engine.send(cmd);
    }

    // ───────────────────────────── grid page ─────────────────────────────

    fn reset_grid(&self, title: &str) -> u64 {
        self.ui.grid_title.set_label(title);
        self.ui.content_page.set_title(title);
        self.ui.grid_flow.remove_all();
        self.ui.grid_more.set_visible(false);
        self.ui.stack.set_visible_child_name("grid");
        self.new_page()
    }

    fn open_grid(self: &Rc<Self>, title: &str, path: &str, params: Value) {
        let page = self.reset_grid(title);
        let limit = params["limit"].as_u64().unwrap_or(25) as u32;
        let (this, path) = (self.clone(), path.to_string());
        glib::spawn_future_local(async move {
            let res = this.engine.api(&path, params).await;
            if this.page_gen.get() != page {
                return;
            }
            match res {
                Ok(v) => this.fill_grid(&v, limit),
                Err(e) => this.grid_message(&format!("Couldn't load: {e}")),
            }
        });
    }

    /// Empty-state / error text in the grid (and a toast for errors).
    fn grid_message(&self, msg: &str) {
        if self.ui.grid_flow.first_child().is_none() {
            let l = gtk::Label::builder().label(msg).wrap(true).css_classes(["dim-label"]).build();
            self.ui.grid_flow.append(&gtk::FlowBoxChild::builder().child(&l).focusable(false).build());
        }
        if msg.starts_with("Couldn't") {
            self.toast(msg);
        }
    }

    fn fill_grid(self: &Rc<Self>, v: &Value, limit: u32) {
        for r in v["data"].as_array().into_iter().flatten() {
            self.ui.grid_flow.append(&self.card(r, None));
        }
        if self.ui.grid_flow.first_child().is_none() {
            self.grid_message("Nothing here yet");
        }
        let next = v["next"].as_str().map(String::from);
        self.ui.grid_more.set_visible(next.is_some());
        *self.grid_next.borrow_mut() = next.map(|n| (n, limit));
    }

    fn grid_load_more(self: &Rc<Self>) {
        let Some((next, limit)) = self.grid_next.borrow_mut().take() else { return };
        self.ui.grid_more.set_visible(false);
        let (path, params) = with_limit(split_next(&next), limit);
        let (this, page) = (self.clone(), self.page_gen.get());
        glib::spawn_future_local(async move {
            let res = this.engine.api(&path, params).await;
            if this.page_gen.get() != page {
                return;
            }
            match res {
                Ok(v) => this.fill_grid(&v, limit),
                Err(e) => {
                    this.toast(&format!("Couldn't load more: {e}"));
                    this.ui.grid_more.set_visible(true);
                    *this.grid_next.borrow_mut() = Some((next, limit));
                }
            }
        });
    }

    // ───────────────────────────── sidebar playlists ─────────────────────────────

    /// List the user's library playlists under "Your Playlists" in the sidebar.
    fn load_sidebar_playlists(self: &Rc<Self>) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            let mut path = "/v1/me/library/playlists".to_string();
            let mut params = json!({"limit": 100});
            let mut rows: Vec<(String, String)> = Vec::new();
            let mut entries: Vec<amlite::mpris::PlaylistEntry> = Vec::new();
            // A few pages at most: the sidebar is for quick access, the Playlists page has all.
            for _ in 0..5 {
                let Ok(v) = this.engine.api(&path, params).await else { break };
                for r in v["data"].as_array().into_iter().flatten() {
                    let id = r["id"].as_str().unwrap_or("");
                    let name = r.pointer("/attributes/name").and_then(Value::as_str).unwrap_or("Untitled");
                    if !id.is_empty() {
                        rows.push((id.to_string(), name.to_string()));
                        let art = r.pointer("/attributes/artwork/url").and_then(Value::as_str).unwrap_or("");
                        entries.push(amlite::mpris::PlaylistEntry {
                            id: id.to_string(),
                            name: name.to_string(),
                            art_url: if art.is_empty() { String::new() } else { art::sized(art, amlite::mpris::ART_SIZE) },
                        });
                    }
                }
                match v["next"].as_str() {
                    Some(n) => (path, params) = with_limit(split_next(n), 100),
                    None => break,
                }
            }
            if !this.authorized.get() {
                return;
            }
            *this.library_playlists.borrow_mut() = rows.clone();
            if let Some(m) = this.mpris.borrow().as_ref() {
                m.set_playlists(entries.clone());
            }
            *this.mpris_playlists.borrow_mut() = entries;
            let list = &this.ui.sidebar_playlists;
            list.remove_all();
            for (id, name) in &rows {
                let row = adw::ActionRow::builder()
                    .title(glib::markup_escape_text(name))
                    .title_lines(1)
                    .activatable(true)
                    .tooltip_text(name)
                    .build();
                row.set_widget_name(id);
                row.add_prefix(&gtk::Image::from_icon_name("media-playlist-consecutive-symbolic"));
                list.append(&row);
            }
            this.ui.sidebar_playlists_header.set_visible(!rows.is_empty());
        });
    }

    fn open_sidebar_playlist(self: &Rc<Self>, id: &str) {
        if !self.authorized.get() {
            return self.set_authorized(false);
        }
        self.ui.sidebar_list.unselect_all();
        self.ui.split.set_show_content(true);
        // Opened from the sidebar: a top-level page, nothing to go back to.
        self.nav_back.borrow_mut().clear();
        self.ui.back_button.set_visible(false);
        self.show_container("playlist", id, true);
    }

    // ───────────────────────────── now playing → album ─────────────────────────────

    /// Open the album of the song that's playing (library or catalog).
    fn open_current_album(self: &Rc<Self>) {
        let Some(t) = self.current.borrow().clone() else { return };
        if !self.authorized.get() {
            return;
        }
        self.ui.split.set_show_content(true);
        if !t.album_id.is_empty() {
            let library = t.album_id.starts_with("l.");
            return self.open_container("album", &t.album_id, library);
        }
        // No album id on the item: ask the API which album the song is on.
        let this = self.clone();
        glib::spawn_future_local(async move {
            let (path, library) = if t.id.starts_with("i.") {
                (format!("/v1/me/library/songs/{}/albums", t.id), true)
            } else {
                (format!("/v1/catalog/{{{{storefrontId}}}}/songs/{}/albums", t.id), false)
            };
            let res = this.engine.api(&path, json!({})).await;
            match res.as_ref().ok().and_then(|v| v.pointer("/data/0/id")).and_then(Value::as_str) {
                Some(id) if this.current.borrow().as_ref().map(|c| &c.id) == Some(&t.id) => {
                    this.open_container("album", id, library)
                }
                Some(_) => {}
                None => this.toast(&format!("Couldn't find the album of “{}”", t.name)),
            }
        });
    }

    // ───────────────────────────── browse pages (Explore, Apple playlists) ─────────────────────────────

    /// Clear the browse page and show it; returns the page generation for late answers.
    fn reset_browse(&self, title: &str) -> u64 {
        self.ui.content_page.set_title(title);
        clear_box(&self.ui.browse_box);
        let l = gtk::Label::builder().label(title).xalign(0.0).css_classes(["title-1"]).build();
        self.ui.browse_box.append(&l);
        self.ui.browse_scroll.vadjustment().set_value(0.0);
        self.ui.stack.set_visible_child_name("browse");
        self.new_page()
    }

    fn browse_heading(&self, title: &str) {
        let l = gtk::Label::builder()
            .label(title)
            .xalign(0.0)
            .css_classes(["title-3", "browse-section"])
            .build();
        self.ui.browse_box.append(&l);
    }

    /// A horizontally scrolling row of cards.
    fn browse_cards(self: &Rc<Self>, title: &str, items: &[Value]) {
        if items.is_empty() {
            return;
        }
        self.browse_heading(title);
        let n = items.len() as u32;
        let flow = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(n)
            .max_children_per_line(n)
            .column_spacing(6)
            .valign(gtk::Align::Start)
            .halign(gtk::Align::Start)
            .build();
        for r in items {
            flow.append(&self.card(r, None));
        }
        let sc = gtk::ScrolledWindow::builder()
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .child(&flow)
            .build();
        self.ui.browse_box.append(&sc);
    }

    /// Top-songs chart as a compact track list (row click plays from there).
    fn browse_songs(self: &Rc<Self>, title: &str, items: &[Value]) {
        let songs: Vec<TrackInfo> = items.iter().map(TrackInfo::from_resource).collect();
        if songs.is_empty() {
            return;
        }
        self.browse_heading(title);
        let lb = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        let ids: Vec<String> = songs.iter().map(|s| s.id.clone()).collect();
        for (i, s) in songs.iter().enumerate() {
            let (e, ids) = (self.engine.clone(), ids.clone());
            let t = self.clone();
            lb.append(&self.track_row(s, move || {
                t.set_mpris_active_playlist(None);
                e.send(json!({"cmd": "setQueue", "kind": "songs", "ids": ids, "startIndex": i}))
            }));
        }
        self.ui.browse_box.append(&lb);
    }

    fn browse_failed(&self, msg: &str) {
        let l = gtk::Label::builder().label(msg).xalign(0.0).wrap(true).css_classes(["dim-label"]).build();
        self.ui.browse_box.append(&l);
        self.toast(msg);
    }

    /// Top-level genres (id, name) from the catalog, "Music" itself left out.
    async fn genres(&self, max: usize) -> Vec<(String, String)> {
        let Ok(v) = self.engine.api("/v1/catalog/{{storefrontId}}/genres", json!({"limit": 50})).await else {
            return Vec::new();
        };
        v["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|g| g["id"].as_str() != Some("34"))
            .filter_map(|g| Some((g["id"].as_str()?.to_string(), g.pointer("/attributes/name")?.as_str()?.to_string())))
            .take(max)
            .collect()
    }

    /// Explore: Apple Music charts (top songs, albums, playlists), overall or for one genre,
    /// with genre buttons to switch.
    fn open_explore(self: &Rc<Self>, genre: Option<(String, String)>) {
        let title = match &genre {
            Some((_, name)) => format!("Explore · {name}"),
            None => "Explore".to_string(),
        };
        if let Some(g) = genre.clone() {
            self.set_route(move |a| a.open_explore(Some(g.clone())));
        }
        let page = self.reset_browse(&title);
        let this = self.clone();
        glib::spawn_future_local(async move {
            let mut params = json!({"types": "songs,albums,playlists", "limit": 20});
            if let Some((id, _)) = &genre {
                params["genre"] = json!(id);
            }
            let res = this.engine.api("/v1/catalog/{{storefrontId}}/charts", params).await;
            if this.page_gen.get() != page {
                return;
            }
            match res {
                Ok(v) => {
                    let chart = |ty: &str| -> (String, Vec<Value>) {
                        let c = v.pointer(&format!("/results/{ty}/0"));
                        let name = c.and_then(|c| c["name"].as_str()).unwrap_or("").to_string();
                        let data = c.and_then(|c| c["data"].as_array()).cloned().unwrap_or_default();
                        (name, data)
                    };
                    let (name, songs) = chart("songs");
                    let n = songs.len().min(10);
                    this.browse_songs(if name.is_empty() { "Top Songs" } else { &name }, &songs[..n]);
                    let (name, albums) = chart("albums");
                    this.browse_cards(if name.is_empty() { "Top Albums" } else { &name }, &albums);
                    let (name, pls) = chart("playlists");
                    this.browse_cards(if name.is_empty() { "Top Playlists" } else { &name }, &pls);
                }
                Err(e) => return this.browse_failed(&format!("Couldn't load charts: {e}")),
            }
            if genre.is_none() {
                let genres = this.genres(24).await;
                if this.page_gen.get() != page || genres.is_empty() {
                    return;
                }
                this.browse_heading("Genres");
                let flow = gtk::FlowBox::builder()
                    .selection_mode(gtk::SelectionMode::None)
                    .min_children_per_line(2)
                    .max_children_per_line(8)
                    .column_spacing(6)
                    .row_spacing(6)
                    .build();
                for g in genres {
                    let b = gtk::Button::builder().label(&g.1).css_classes(["pill", "genre-chip"]).build();
                    let t = this.clone();
                    b.connect_clicked(move |_| {
                        t.push_nav();
                        t.open_explore(Some(g.clone()));
                    });
                    flow.append(&gtk::FlowBoxChild::builder().child(&b).focusable(false).css_classes(["card-child"]).build());
                }
                this.ui.browse_box.append(&flow);
            }
        });
    }

    /// Apple Music's own (editorial) playlists: the top playlists overall and per genre.
    fn open_curated(self: &Rc<Self>) {
        let page = self.reset_browse("Apple Music Playlists");
        let this = self.clone();
        glib::spawn_future_local(async move {
            let top = this
                .engine
                .api("/v1/catalog/{{storefrontId}}/charts", json!({"types": "playlists", "limit": 24}))
                .await;
            if this.page_gen.get() != page {
                return;
            }
            let playlists = |v: &Value| v.pointer("/results/playlists/0/data").and_then(Value::as_array).cloned().unwrap_or_default();
            match &top {
                Ok(v) => this.browse_cards("Top Playlists", &playlists(v)),
                Err(e) => return this.browse_failed(&format!("Couldn't load Apple Music playlists: {e}")),
            }
            let mut seen: std::collections::HashSet<String> = top
                .as_ref()
                .map(|v| playlists(v).iter().filter_map(|p| p["id"].as_str().map(String::from)).collect())
                .unwrap_or_default();
            for (gid, gname) in this.genres(10).await {
                let res = this
                    .engine
                    .api("/v1/catalog/{{storefrontId}}/charts", json!({"types": "playlists", "genre": gid, "limit": 16}))
                    .await;
                if this.page_gen.get() != page {
                    return;
                }
                let Ok(v) = res else { continue };
                let items: Vec<Value> = playlists(&v)
                    .into_iter()
                    .filter(|p| seen.insert(p["id"].as_str().unwrap_or("").to_string()))
                    .collect();
                this.browse_cards(&gname, &items);
            }
        });
    }

    // ───────────────────────────── search ─────────────────────────────

    // ───────────────────────────── queue ─────────────────────────────

    pub fn refresh_queue(self: &Rc<Self>) {
        let this = self.clone();
        glib::spawn_future_local(async move {
            let v = match this.engine.request(json!({"cmd": "getQueue"})).await {
                Ok(v) => v,
                Err(e) => return this.toast(&format!("Couldn't read the queue: {e}")),
            };
            let pos = v["position"].as_i64().unwrap_or(-1);
            let items = v["items"].as_array().cloned().unwrap_or_default();
            this.ui.queue_clear.set_sensitive((items.len() as i64) > pos + 1);
            this.fill_queue(&this.ui.queue_list, &items, pos, 0);
            let compact = this.compact.borrow().clone();
            if let Some(c) = compact {
                // the small player's title already is the current song
                this.fill_queue(&c.queue_list, &items, pos, (pos + 1).max(0) as usize);
            }
        });
    }

    fn fill_queue(self: &Rc<Self>, list: &gtk::ListBox, items: &[Value], pos: i64, from: usize) {
        list.remove_all();
        for (i, it) in items.iter().enumerate().skip(from) {
            let t = TrackInfo::from_item(it);
            let e = self.engine.clone();
            let row = self.track_row(&t, move || e.send(json!({"cmd": "changeToIndex", "index": i})));
            let i = i as i64;
            if i == pos {
                row.add_css_class("accent");
                row.set_subtitle(&format!("▶ Now playing · {}", glib::markup_escape_text(&t.artist)));
            } else if i < pos {
                row.set_opacity(0.5);
            } else {
                self.make_queue_row_editable(&row, i);
            }
            list.append(&row);
        }
    }

    /// Upcoming queue rows: a remove button, and a drag handle to reorder (drop onto another
    /// upcoming row to move there).
    fn make_queue_row_editable(self: &Rc<Self>, row: &adw::ActionRow, index: i64) {
        let rm = gtk::Button::builder()
            .icon_name("list-remove-symbolic")
            .tooltip_text("Remove from queue")
            .valign(gtk::Align::Center)
            .css_classes(["flat", "circular"])
            .build();
        let t = self.clone();
        rm.connect_clicked(move |_| t.queue_edit(json!({"cmd": "removeFromQueue", "index": index})));
        row.add_suffix(&rm);

        let handle = gtk::Image::builder()
            .icon_name("list-drag-handle-symbolic")
            .tooltip_text("Drag to reorder")
            .css_classes(["dim-label"])
            .build();
        handle.set_cursor_from_name(Some("grab"));
        row.add_prefix(&handle);
        let drag = gtk::DragSource::builder().actions(gtk::gdk::DragAction::MOVE).build();
        drag.connect_prepare(move |_, _, _| Some(gtk::gdk::ContentProvider::for_value(&(index as i32).to_value())));
        let r = row.clone();
        drag.connect_drag_begin(move |src, _| {
            let snap = gtk::WidgetPaintable::new(Some(&r));
            src.set_icon(Some(&snap), 0, 0);
            r.add_css_class("dragging");
        });
        let r = row.clone();
        drag.connect_drag_end(move |_, _, _| r.remove_css_class("dragging"));
        row.add_controller(drag);

        let drop = gtk::DropTarget::new(i32::static_type(), gtk::gdk::DragAction::MOVE);
        let t = self.clone();
        drop.connect_drop(move |_, value, _, _| {
            let Ok(from) = value.get::<i32>() else { return false };
            if from as i64 == index {
                return false;
            }
            t.queue_edit(json!({"cmd": "moveInQueue", "from": from, "to": index}));
            true
        });
        let r = row.clone();
        drop.connect_enter(move |_, _, _| {
            r.add_css_class("drop-target");
            gtk::gdk::DragAction::MOVE
        });
        let r = row.clone();
        drop.connect_leave(move |_| r.remove_css_class("drop-target"));
        row.add_controller(drop);
    }

    /// Send a queue-editing command, then show the new queue.
    fn queue_edit(self: &Rc<Self>, cmd: Value) {
        let t = self.clone();
        glib::spawn_future_local(async move {
            if let Err(e) = t.engine.request(cmd).await {
                t.toast(&format!("Couldn't change the queue: {e}"));
            }
            t.refresh_queue();
        });
    }

    // ───────────────────────────── settings ─────────────────────────────

    fn load_settings_into_form(&self) {
        let c = self.cfg.borrow().clone();
        let ui = &self.ui;
        ui.set_web_token.set_active(c.apple.allow_web_token);
        ui.set_token.set_text(&c.apple.developer_token);
        ui.set_team.set_text(&c.apple.team_id);
        ui.set_key_id.set_text(&c.apple.key_id);
        ui.set_p8.set_text(&c.apple.private_key_path);
        ui.set_origin.set_text(&c.apple.origin);
        ui.set_autoplay.set_selected(autoplay_index(c.playback.autoplay));
        ui.set_quality.set_selected(quality_index(c.playback.quality));
        ui.set_crossfade.set_value(c.playback.crossfade_secs());
        ui.set_low_memory.set_active(c.ui.low_memory);
        ui.set_artwork_accent.set_active(c.ui.artwork_accent);
        ui.set_discord.set_active(c.discord.enabled);
        ui.set_discord_id.set_text(&c.discord.client_id);
        ui.set_lastfm.set_active(c.lastfm.enabled);
        ui.set_lastfm_key.set_text(&c.lastfm.api_key);
        ui.set_lastfm_secret.set_text(&c.lastfm.api_secret);
        ui.set_lastfm_user.set_text(&c.lastfm.username);
        ui.set_lastfm_pass.set_text("");
    }

    fn save_settings(self: &Rc<Self>) {
        let ui = &self.ui;
        let engine_changed;
        {
            let mut c = self.cfg.borrow_mut();
            let before = (
                c.apple.allow_web_token,
                c.apple.developer_token.clone(),
                c.apple.team_id.clone(),
                c.apple.key_id.clone(),
                c.apple.private_key_path.clone(),
                c.apple.origin.clone(),
            );
            c.apple.developer_token = ui.set_token.text().trim().to_string();
            c.apple.allow_web_token = ui.set_web_token.is_active();
            c.apple.team_id = ui.set_team.text().trim().to_string();
            c.apple.key_id = ui.set_key_id.text().trim().to_string();
            c.apple.private_key_path = ui.set_p8.text().trim().to_string();
            c.apple.origin = ui.set_origin.text().trim().to_string();
            c.ui.low_memory = ui.set_low_memory.is_active();
            c.ui.artwork_accent = ui.set_artwork_accent.is_active();
            c.discord.enabled = ui.set_discord.is_active();
            c.discord.client_id = ui.set_discord_id.text().trim().to_string();
            c.lastfm.enabled = ui.set_lastfm.is_active();
            c.lastfm.api_key = ui.set_lastfm_key.text().trim().to_string();
            c.lastfm.api_secret = ui.set_lastfm_secret.text().trim().to_string();
            c.lastfm.username = ui.set_lastfm_user.text().trim().to_string();
            engine_changed = before
                != (
                    c.apple.allow_web_token,
                    c.apple.developer_token.clone(),
                    c.apple.team_id.clone(),
                    c.apple.key_id.clone(),
                    c.apple.private_key_path.clone(),
                    c.apple.origin.clone(),
                );
            if let Err(e) = c.save() {
                drop(c);
                self.toast(&format!("Couldn't save settings: {e}"));
                return;
            }
        }
        let password = ui.set_lastfm_pass.text().to_string();
        ui.set_lastfm_pass.set_text("");
        self.integ.send(IntegMsg::Reconfigure(self.cfg.borrow().clone(), (!password.is_empty()).then_some(password)));
        self.set_autoplay_mode(ui.set_autoplay.selected());
        let cur = self.current.borrow().clone();
        self.update_accent(cur.as_ref());
        if engine_changed {
            self.start_engine();
        }
        self.toast("Settings saved");
    }

    // ───────────────────────────── MPRIS ─────────────────────────────

    fn start_mpris(self: &Rc<Self>) {
        let (tx, rx) = async_channel::unbounded();
        let this = self.clone();
        glib::spawn_future_local(async move {
            match amlite::mpris::Mpris::start(tx).await {
                Ok(m) => {
                    // Sync state that may have been set before the server was up.
                    m.set_shuffle(this.ui.shuffle_button.is_active());
                    m.set_repeat(this.repeat.get());
                    m.set_volume(this.ui.volume_adj.value());
                    if let Some(t) = this.current.borrow().as_ref() {
                        m.set_track(t);
                        if let Some(l) = this.lyrics.borrow().as_ref().filter(|l| !l.is_empty()) {
                            m.set_lyrics_text(Some(&l.to_lrc()));
                        }
                        m.set_playing(this.playing.get());
                    }
                    m.set_playlists(this.mpris_playlists.borrow().clone());
                    *this.mpris.borrow_mut() = Some(m);
                    this.sync_mpris_queue();
                    if let Some(t) = this.current.borrow().clone() {
                        this.update_mpris_stats(t);
                    }
                }
                Err(e) => eprintln!("[mpris] disabled: {e}"),
            }
        });
        let this = self.clone();
        glib::spawn_future_local(async move {
            use amlite::mpris::MprisCmd;
            while let Ok(cmd) = rx.recv().await {
                let e = &this.engine;
                match cmd {
                    MprisCmd::Play => e.send(json!({"cmd": "play"})),
                    MprisCmd::Pause => e.send(json!({"cmd": "pause"})),
                    MprisCmd::PlayPause => e.send(json!({"cmd": "toggle"})),
                    MprisCmd::Stop => e.send(json!({"cmd": "stop"})),
                    MprisCmd::Next => e.send(json!({"cmd": "next"})),
                    MprisCmd::Previous => e.send(json!({"cmd": "previous"})),
                    MprisCmd::Seek(off_us) => e.send(json!({"cmd": "seek",
                        "position": (this.position.get() + off_us as f64 / 1e6).max(0.0)})),
                    MprisCmd::SetPosition(us) => e.send(json!({"cmd": "seek", "position": us as f64 / 1e6})),
                    MprisCmd::Volume(v) => this.ui.volume_adj.set_value(v.clamp(0.0, 1.0)),
                    // Through the UI controls, whose handlers update the engine and MPRIS.
                    MprisCmd::SetShuffle(on) => this.ui.shuffle_button.set_active(on),
                    MprisCmd::SetRepeat(mode) => this.set_repeat_mode(mode),
                    MprisCmd::Raise => this.ui.window.present(),
                    MprisCmd::Quit => {
                        let _ = WidgetExt::activate_action(&this.ui.window, "app.quit", None);
                    }
                    MprisCmd::Open { kind, id } => {
                        let pl = (kind == amlite::mpris::LinkKind::Playlist).then(|| this.playlist_entry(&id, ""));
                        this.set_mpris_active_playlist(pl);
                        let cmd = json!({"cmd": "setQueue", "kind": kind.queue_kind(), "ids": [id], "shuffle": false});
                        let t = this.clone();
                        glib::spawn_future_local(async move {
                            if let Err(e) = t.engine.request(cmd).await {
                                t.toast(&format!("Couldn't play that link: {e}"));
                            }
                        });
                    }
                    MprisCmd::GoTo(i) => e.send(json!({"cmd": "changeToIndex", "index": i})),
                    MprisCmd::Remove(i) => this.queue_edit(json!({"cmd": "removeFromQueue", "index": i})),
                    MprisCmd::AddSong { id, next, play } => {
                        let t = this.clone();
                        glib::spawn_future_local(async move {
                            let cmd = json!({"cmd": if next { "playNext" } else { "playLater" }, "ids": [id]});
                            match t.engine.request(cmd).await {
                                Ok(_) if play => t.engine.send(json!({"cmd": "next"})),
                                Ok(_) => {}
                                Err(e) => t.toast(&format!("Couldn't add to the queue: {e}")),
                            }
                        });
                    }
                    MprisCmd::ActivatePlaylist(id) => {
                        this.set_mpris_active_playlist(Some(this.playlist_entry(&id, "")));
                        e.send(json!({"cmd": "setQueue", "kind": "playlist", "ids": [id], "shuffle": false}));
                    }
                }
            }
        });
    }

    /// Push the engine's queue to MPRIS `TrackList`.
    pub(super) fn sync_mpris_queue(self: &Rc<Self>) {
        if self.mpris.borrow().is_none() {
            return;
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            let Ok(v) = this.engine.request(json!({"cmd": "getQueue"})).await else { return };
            let items: Vec<TrackInfo> =
                v["items"].as_array().into_iter().flatten().map(TrackInfo::from_item).collect();
            if let Some(m) = this.mpris.borrow().as_ref() {
                m.set_queue(items, v["position"].as_i64().unwrap_or(-1));
            }
        });
    }

    /// The rating endpoint type and id for a track.
    pub(super) fn track_rating_id(t: &TrackInfo) -> (&'static str, String) {
        if t.id.starts_with("i.") && t.catalog_id.is_empty() {
            ("library-songs", t.id.clone())
        } else {
            ("songs", t.catalog_or_id().to_string())
        }
    }

    /// Loved state (Apple) and play count / last play (local history) of the current
    /// track → MPRIS `xesam:userRating`, `xesam:useCount`, `xesam:lastUsed`.
    fn update_mpris_stats(self: &Rc<Self>, t: TrackInfo) {
        if self.mpris.borrow().is_none() {
            return;
        }
        let (mut plays, mut last) = (0u32, None::<i64>);
        for e in self.history.borrow().events().iter().filter(|e| e.id == t.id) {
            if !matches!(e.kind, amlite::history::EventKind::Skip) {
                plays += 1;
                last = Some(last.map_or(e.time, |l: i64| l.max(e.time)));
            }
        }
        let this = self.clone();
        glib::spawn_future_local(async move {
            let (ty, id) = Self::track_rating_id(&t);
            let rating = if this.authorized.get() && !this.mock && !id.is_empty() {
                match this.engine.api(&format!("/v1/me/ratings/{ty}/{id}"), json!({})).await {
                    Ok(v) => Some(v.pointer("/data/0/attributes/value").and_then(Value::as_i64).unwrap_or(0)),
                    // 404 = not rated.
                    Err(e) if e.contains("404") => Some(0),
                    Err(_) => None,
                }
            } else {
                None
            };
            if this.current.borrow().as_ref().map(|c| &c.id) != Some(&t.id) {
                return;
            }
            if let Some(m) = this.mpris.borrow().as_ref() {
                m.set_stats(amlite::mpris::TrackStats { rating, play_count: plays, last_played: last });
            }
        });
    }

    /// A rating was changed in the app: refresh MPRIS if it is the current track's.
    pub(super) fn note_rating(self: &Rc<Self>, ty: &str, id: &str) {
        let cur = self.current.borrow().clone();
        if let Some(t) = cur
            && Self::track_rating_id(&t) == (ty, id.to_string())
        {
            self.update_mpris_stats(t);
        }
    }

    /// A playlist for MPRIS `ActivePlaylist`: the library entry when known.
    fn playlist_entry(&self, id: &str, name: &str) -> amlite::mpris::PlaylistEntry {
        self.mpris_playlists.borrow().iter().find(|p| p.id == id).cloned().unwrap_or_else(|| {
            amlite::mpris::PlaylistEntry { id: id.to_string(), name: name.to_string(), art_url: String::new() }
        })
    }

    pub(super) fn set_mpris_active_playlist(&self, p: Option<amlite::mpris::PlaylistEntry>) {
        if let Some(m) = self.mpris.borrow().as_ref() {
            m.set_active_playlist(p);
        }
    }

    /// Repeat mode 0 none / 1 one / 2 all: button, engine and MPRIS `LoopStatus`.
    fn set_repeat_mode(&self, mode: u8) {
        let m = mode.min(2);
        self.repeat.set(m);
        let (icon, tip) = match m {
            1 => ("media-playlist-repeat-song-symbolic", "Repeat: one"),
            2 => ("media-playlist-repeat-symbolic", "Repeat: all"),
            _ => ("media-playlist-repeat-symbolic", "Repeat: off"),
        };
        let b = &self.ui.repeat_button;
        b.set_icon_name(icon);
        b.set_tooltip_text(Some(tip));
        b.set_opacity(if m == 0 { 0.5 } else { 1.0 });
        self.engine.send(json!({"cmd": "setRepeat", "mode": m}));
        if let Some(mp) = self.mpris.borrow().as_ref() {
            mp.set_repeat(m);
        }
    }

    pub fn shutdown(&self) {
        self.save_session();
        self.tray.clear_sync();
        self.finish_track_accounting();
        self.integ.send(IntegMsg::Clear);
        self.engine.stop();
    }
}
