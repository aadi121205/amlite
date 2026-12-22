//! Full-screen "Now Playing" view (blurred artwork backdrop, big art, transport, synced
//! word-by-word lyrics) and the compact mini player window.
//!
//! The full-screen view lives in a `gtk::Stack` that wraps the window's original content
//! ("main") so it can slide up over it ("nowplaying"). The mini player is a separate, small
//! undecorated window that only hides when closed.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::json;

use amlite::lyrics::{Lyrics, Word};
use amlite::model::TrackInfo;

use super::{fmt_time, App};
use crate::art;

const CSS: &str = r#"
.np-root { background-color: #17191f; color: #ffffff; }
.np-bg { filter: blur(56px) saturate(160%) brightness(72%); }
.np-shade {
  background-image:
    radial-gradient(ellipse at 25% 40%, alpha(black, 0.0), alpha(black, 0.38)),
    linear-gradient(to bottom, alpha(black, 0.22), alpha(black, 0.50));
}
.np-header { background: none; box-shadow: none; color: #ffffff; }
.np-root button.flat, .np-mini button.flat { color: #ffffff; }
.np-root button.flat:hover, .np-mini button.flat:hover { background-color: alpha(white, 0.12); }
.np-root button.flat:active, .np-mini button.flat:active { background-color: alpha(white, 0.22); }
.np-art {
  border-radius: 14px;
  background-color: alpha(white, 0.08);
  box-shadow: 0 22px 60px alpha(black, 0.55), 0 4px 14px alpha(black, 0.35);
}
.np-title { font-size: 1.4em; font-weight: 800; }
.np-sub { font-size: 1.05em; opacity: 0.72; }
.np-time { font-feature-settings: "tnum"; font-size: 0.82em; opacity: 0.7; }
.np-scale { padding: 6px 0; }
.np-scale trough { background-color: alpha(white, 0.22); min-height: 6px; border-radius: 3px; }
.np-scale highlight { background-color: var(--accent-bg-color); border-radius: 3px; }
.np-scale slider { background-color: #ffffff; min-width: 14px; min-height: 14px; margin: -5px; box-shadow: 0 1px 4px alpha(black, 0.4); }
.np-vol trough { min-height: 4px; }
.np-vol highlight { background-color: alpha(white, 0.85); }
.np-vol image { opacity: 0.7; }
.np-ctl { min-width: 52px; min-height: 52px; -gtk-icon-size: 26px; border-radius: 9999px; }
.np-play {
  min-width: 68px; min-height: 68px; -gtk-icon-size: 30px; border-radius: 9999px;
  background-color: var(--accent-bg-color); color: #ffffff;
  box-shadow: 0 6px 18px alpha(black, 0.35);
}
.np-play:hover { background-color: mix(var(--accent-bg-color), white, 0.12); }
.np-play:active { background-color: mix(var(--accent-bg-color), black, 0.12); }
.np-lyrics-scroll, .np-lyrics-scroll > viewport { background: none; }
.np-line { padding: 6px 12px; border-radius: 14px; transition: background-color 200ms ease; }
.np-line.np-seekable:hover { background-color: alpha(white, 0.07); }
.np-lyric { font-size: 1.9em; font-weight: 800; opacity: 0.32; transition: opacity 320ms ease; }
.np-line.np-past .np-lyric { opacity: 0.22; }
.np-line.np-current .np-lyric { opacity: 1.0; }
.np-lyric-bg { font-size: 1.15em; font-weight: 600; opacity: 0.25; transition: opacity 320ms ease; }
.np-line.np-current .np-lyric-bg { opacity: 0.7; }
.np-narrow .np-lyric { font-size: 1.5em; }
.np-narrow .np-play { min-width: 60px; min-height: 60px; }
.np-unsynced .np-lyric { font-size: 1.45em; opacity: 0.85; }
.np-empty { font-size: 1.2em; opacity: 0.6; }
/* mini player */
.np-mini { background-color: #17191f; color: #ffffff; }
.np-mini .np-bg { filter: blur(28px) saturate(160%) brightness(60%); }
.np-mini-art { border-radius: 8px; box-shadow: 0 3px 10px alpha(black, 0.45); background-color: alpha(white, 0.08); }
.np-mini-title { font-weight: 800; }
.np-mini-sub { font-size: 0.88em; opacity: 0.72; }
.np-mini button.flat { min-width: 32px; min-height: 32px; padding: 2px; }
.np-mini .np-mini-play { -gtk-icon-size: 20px; }
.np-mini-progress trough { min-height: 3px; background-color: alpha(white, 0.18); border-radius: 0; }
.np-mini-progress progress { min-height: 3px; background-color: var(--accent-bg-color); border-radius: 0; }
"#;

/// Load [`CSS`] once per display.
fn load_css() {
    thread_local!(static LOADED: Cell<bool> = const { Cell::new(false) });
    if LOADED.with(|l| l.replace(true)) {
        return;
    }
    let Some(display) = gtk::gdk::Display::default() else { return };
    let provider = gtk::CssProvider::new();
    provider.load_from_string(CSS);
    gtk::style_context_add_provider_for_display(&display, &provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
}

/// Pause auto-scroll this long after the user scrolls the lyrics by hand.
const USER_SCROLL_HOLD: Duration = Duration::from_secs(4);
/// Lyrics column is stacked under the art below this width.
const NARROW: &str = "max-width: 800sp";

struct LyricRow {
    row: gtk::Box,
    label: gtk::Label,
    text: String,
    words: Vec<Word>,
}

pub struct NowPlaying {
    me: Weak<NowPlaying>,
    app: Weak<App>,
    stack: gtk::Stack,
    /// The stack child under this view: the browser ("main") or the small player.
    base: Cell<&'static str>,
    view: adw::BreakpointBin,
    bg: gtk::Picture,
    body: gtk::Box,
    left: adw::Clamp,
    art_clamp: adw::Clamp,
    art_frame: gtk::AspectFrame,
    art: gtk::Picture,
    title: gtk::Label,
    subtitle: gtk::Label,
    seek_adj: gtk::Adjustment,
    pos_label: gtk::Label,
    dur_label: gtk::Label,
    play_btn: gtk::Button,
    vol_row: gtk::Box,
    close_btn: gtk::Button,
    lyrics_scroll: gtk::ScrolledWindow,
    lyrics_box: gtk::Box,
    scroll_anim: adw::TimedAnimation,
    rows: RefCell<Vec<LyricRow>>,
    lyrics: RefCell<Option<Lyrics>>,
    cur_line: Cell<Option<usize>>,
    cur_word: Cell<usize>,
    /// Last lyric position and when it was reported, to extrapolate word timing between calls.
    anchor: Cell<(u64, Instant)>,
    user_scroll_until: Cell<Option<Instant>>,
    narrow: Cell<bool>,
    playing: Cell<bool>,
    dur: Cell<f64>,
    tick: RefCell<Option<gtk::TickCallbackId>>,
    // mini player
    mini: adw::Window,
    mini_bg: gtk::Picture,
    mini_art: gtk::Image,
    mini_title: gtk::Label,
    mini_artist: gtk::Label,
    mini_play: gtk::Button,
    mini_progress: gtk::ProgressBar,
}

fn icon_button(icon: &str, tooltip: &str, classes: &[&str]) -> gtk::Button {
    let b = gtk::Button::from_icon_name(icon);
    b.set_tooltip_text(Some(tooltip));
    b.set_valign(gtk::Align::Center);
    for c in classes {
        b.add_css_class(c);
    }
    b
}

fn label(classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::builder()
        .xalign(0.0)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .build();
    for c in classes {
        l.add_css_class(c);
    }
    l
}

/// Cover-scaled, blurred artwork layer (CSS `filter` does the blur; the texture is tiny).
fn blurred_picture() -> gtk::Picture {
    let p = gtk::Picture::builder()
        .content_fit(gtk::ContentFit::Cover)
        .can_shrink(true)
        .hexpand(true)
        .vexpand(true)
        .can_target(false)
        .build();
    p.add_css_class("np-bg");
    p
}

fn play_icon(playing: bool) -> &'static str {
    if playing { "media-playback-pause-symbolic" } else { "media-playback-start-symbolic" }
}

/// Markup for a word-timed line with the first `sung` words bright and the rest dimmed.
fn word_markup(words: &[Word], sung: usize) -> String {
    let (done, todo): (String, String) = (
        words[..sung.min(words.len())].iter().map(|w| w.text.as_str()).collect(),
        words[sung.min(words.len())..].iter().map(|w| w.text.as_str()).collect(),
    );
    let mut m = String::new();
    if !done.is_empty() {
        m.push_str(&glib::markup_escape_text(&done));
    }
    if !todo.is_empty() {
        m.push_str("<span alpha=\"38%\">");
        m.push_str(&glib::markup_escape_text(&todo));
        m.push_str("</span>");
    }
    m
}

impl NowPlaying {
    /// Builds both views. Wraps the window's current content in a gtk::Stack
    /// ("main" = existing content, "nowplaying" = the full-screen view) with a
    /// slide-up / crossfade transition. Creates (but doesn't show) the mini player window.
    pub fn new(app: &Rc<App>) -> Rc<NowPlaying> {
        load_css();
        let window = &app.ui.window;

        // ── full-screen view ──
        let bg = blurred_picture();
        let shade = gtk::Box::builder().hexpand(true).vexpand(true).can_target(false).build();
        shade.add_css_class("np-shade");

        let close_btn = icon_button("go-down-symbolic", "Close Now Playing (Esc)", &["flat", "circular"]);
        let header = adw::HeaderBar::new();
        header.add_css_class("np-header");
        header.set_title_widget(Some(&gtk::Box::new(gtk::Orientation::Horizontal, 0)));
        header.pack_start(&close_btn);

        // left column: art, title, seek, transport, volume
        let art = gtk::Picture::builder()
            .content_fit(gtk::ContentFit::Cover)
            .can_shrink(true)
            .overflow(gtk::Overflow::Hidden)
            .build();
        art.add_css_class("np-art");
        let art_frame = gtk::AspectFrame::new(0.5, 0.5, 1.0, false);
        art_frame.set_child(Some(&art));
        art_frame.set_vexpand(true);
        art_frame.set_margin_bottom(28);
        let art_clamp = adw::Clamp::builder().maximum_size(560).tightening_threshold(560).child(&art_frame).build();
        art_clamp.set_vexpand(true);

        let title = label(&["np-title"]);
        let subtitle = label(&["np-sub"]);
        subtitle.set_margin_top(2);
        title.set_xalign(0.5);
        subtitle.set_xalign(0.5);

        let seek_adj = gtk::Adjustment::new(0.0, 0.0, 1.0, 1.0, 10.0, 0.0);
        let seek = gtk::Scale::new(gtk::Orientation::Horizontal, Some(&seek_adj));
        seek.set_draw_value(false);
        seek.add_css_class("np-scale");
        seek.set_margin_top(12);
        let pos_label = label(&["np-time"]);
        let dur_label = label(&["np-time"]);
        dur_label.set_xalign(1.0);
        dur_label.set_hexpand(true);
        let times = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        times.append(&pos_label);
        times.append(&dur_label);

        let prev_btn = icon_button("media-skip-backward-symbolic", "Previous", &["flat", "np-ctl"]);
        let play_btn = icon_button(play_icon(false), "Play / Pause", &["np-play"]);
        let next_btn = icon_button("media-skip-forward-symbolic", "Next", &["flat", "np-ctl"]);
        let transport = gtk::Box::builder().spacing(28).halign(gtk::Align::Center).margin_top(10).build();
        transport.append(&prev_btn);
        transport.append(&play_btn);
        transport.append(&next_btn);

        let vol = gtk::Scale::new(gtk::Orientation::Horizontal, Some(&app.ui.volume_adj));
        vol.set_draw_value(false);
        vol.set_hexpand(true);
        vol.add_css_class("np-scale");
        vol.add_css_class("np-vol");
        let vol_row = gtk::Box::builder().spacing(10).margin_top(14).margin_start(24).margin_end(24).build();
        vol_row.add_css_class("np-vol");
        vol_row.append(&gtk::Image::from_icon_name("audio-volume-low-symbolic"));
        vol_row.append(&vol);
        vol_row.append(&gtk::Image::from_icon_name("audio-volume-high-symbolic"));

        let left_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        left_box.append(&art_clamp);
        left_box.append(&title);
        left_box.append(&subtitle);
        left_box.append(&seek);
        left_box.append(&times);
        left_box.append(&transport);
        left_box.append(&vol_row);
        let left = adw::Clamp::builder().maximum_size(520).tightening_threshold(520).child(&left_box).build();
        left.set_valign(gtk::Align::Fill);

        // right column: lyrics
        let lyrics_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(24)
            .margin_bottom(360)
            .margin_end(12)
            .build();
        let lyrics_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::External)
            .hexpand(true)
            .vexpand(true)
            .child(&lyrics_box)
            .build();
        lyrics_scroll.add_css_class("np-lyrics-scroll");

        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .homogeneous(true)
            .spacing(56)
            .margin_start(56)
            .margin_end(40)
            .margin_top(8)
            .margin_bottom(40)
            .vexpand(true)
            .build();
        body.append(&left);
        body.append(&lyrics_scroll);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.append(&header);
        content.append(&body);

        let overlay = gtk::Overlay::new();
        overlay.add_css_class("np-root");
        overlay.set_overflow(gtk::Overflow::Hidden);
        overlay.set_child(Some(&bg));
        overlay.add_overlay(&shade);
        overlay.add_overlay(&content);

        let view = adw::BreakpointBin::new();
        view.set_size_request(360, 400);
        view.set_child(Some(&overlay));

        // Wrap the window content, inside the toast overlay so every view shows toasts. Not
        // homogeneous: a hidden view's minimum size must not stretch the one on screen.
        let stack = gtk::Stack::builder().hhomogeneous(false).vhomogeneous(false).transition_duration(380).build();
        if let Some(main) = app.ui.toasts.child() {
            app.ui.toasts.set_child(None::<&gtk::Widget>);
            stack.add_named(&main, Some("main"));
        }
        stack.add_named(&view, Some("nowplaying"));
        stack.set_visible_child_name("main");
        app.ui.toasts.set_child(Some(&stack));

        let scroll_anim = adw::TimedAnimation::new(
            &lyrics_scroll,
            0.0,
            0.0,
            550,
            adw::PropertyAnimationTarget::new(&lyrics_scroll.vadjustment(), "value"),
        );
        scroll_anim.set_easing(adw::Easing::EaseOutCubic);

        // ── mini player ──
        let mini_bg = blurred_picture();
        let mini_shade = gtk::Box::builder().hexpand(true).vexpand(true).can_target(false).build();
        mini_shade.add_css_class("np-shade");
        let mini_art = gtk::Image::builder().pixel_size(76).overflow(gtk::Overflow::Hidden).valign(gtk::Align::Center).build();
        mini_art.add_css_class("np-mini-art");
        let mini_title = label(&["np-mini-title"]);
        let mini_artist = label(&["np-mini-sub"]);
        let mini_prev = icon_button("media-skip-backward-symbolic", "Previous", &["flat", "circular"]);
        let mini_play = icon_button(play_icon(false), "Play / Pause", &["flat", "circular", "np-mini-play"]);
        let mini_next = icon_button("media-skip-forward-symbolic", "Next", &["flat", "circular"]);
        let mini_return = icon_button("view-fullscreen-symbolic", "Show main window", &["flat", "circular"]);
        let mini_close = icon_button("window-close-symbolic", "Close mini player", &["flat", "circular"]);
        let mini_ctl = gtk::Box::builder().spacing(2).margin_top(4).build();
        mini_ctl.append(&mini_prev);
        mini_ctl.append(&mini_play);
        mini_ctl.append(&mini_next);
        let spacer = gtk::Box::builder().hexpand(true).build();
        mini_ctl.append(&spacer);
        mini_ctl.append(&mini_return);
        mini_ctl.append(&mini_close);
        let mini_text = gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).valign(gtk::Align::Center).build();
        mini_text.append(&mini_title);
        mini_text.append(&mini_artist);
        mini_text.append(&mini_ctl);
        let mini_row = gtk::Box::builder()
            .spacing(14)
            .margin_start(14)
            .margin_end(10)
            .margin_top(12)
            .margin_bottom(12)
            .vexpand(true)
            .build();
        mini_row.append(&mini_art);
        mini_row.append(&mini_text);
        let mini_progress = gtk::ProgressBar::new();
        mini_progress.add_css_class("np-mini-progress");
        mini_progress.set_valign(gtk::Align::End);
        let mini_col = gtk::Box::new(gtk::Orientation::Vertical, 0);
        mini_col.append(&mini_row);
        mini_col.append(&mini_progress);
        let mini_handle = gtk::WindowHandle::new();
        mini_handle.set_child(Some(&mini_col));
        let mini_overlay = gtk::Overlay::new();
        mini_overlay.add_css_class("np-mini");
        mini_overlay.set_overflow(gtk::Overflow::Hidden);
        mini_overlay.set_child(Some(&mini_bg));
        mini_overlay.add_overlay(&mini_shade);
        mini_overlay.add_overlay(&mini_handle);
        // The overlay's size comes from its main child; give it the window's size.
        mini_overlay.set_size_request(360, 110);
        let mini = adw::Window::builder()
            .title("amlite mini player")
            .default_width(360)
            .default_height(110)
            .resizable(false)
            .hide_on_close(true)
            .content(&mini_overlay)
            .build();
        mini.add_css_class("np-mini-window");
        // AdwWindow falls back to a 360×200 minimum without an explicit size request.
        mini.set_size_request(360, 110);

        let np = Rc::new_cyclic(|me| NowPlaying {
            me: me.clone(),
            app: Rc::downgrade(app),
            stack,
            base: Cell::new("main"),
            view,
            bg,
            body,
            left,
            art_clamp,
            art_frame,
            art,
            title,
            subtitle,
            seek_adj,
            pos_label,
            dur_label,
            play_btn,
            vol_row,
            close_btn,
            lyrics_scroll,
            lyrics_box,
            scroll_anim,
            rows: RefCell::new(Vec::new()),
            lyrics: RefCell::new(None),
            cur_line: Cell::new(None),
            cur_word: Cell::new(usize::MAX),
            anchor: Cell::new((0, Instant::now())),
            user_scroll_until: Cell::new(None),
            narrow: Cell::new(false),
            playing: Cell::new(false),
            dur: Cell::new(0.0),
            tick: RefCell::new(None),
            mini,
            mini_bg,
            mini_art,
            mini_title,
            mini_artist,
            mini_play,
            mini_progress,
        });

        // ── signals ──
        let w = Rc::downgrade(&np);
        np.close_btn.connect_clicked(move |_| {
            if let Some(np) = w.upgrade() {
                np.close_fullscreen();
            }
        });
        for (btn, cmd) in [
            (&prev_btn, "previous"),
            (&np.play_btn, "toggle"),
            (&next_btn, "next"),
            (&mini_prev, "previous"),
            (&np.mini_play, "toggle"),
            (&mini_next, "next"),
        ] {
            let a = Rc::downgrade(app);
            btn.connect_clicked(move |_| {
                if let Some(a) = a.upgrade() {
                    a.engine.send(json!({"cmd": cmd}));
                }
            });
        }
        let a = Rc::downgrade(app);
        seek.connect_change_value(move |_, _, v| {
            if let Some(a) = a.upgrade() {
                a.engine.send(json!({"cmd": "seek", "position": v.max(0.0)}));
            }
            glib::Propagation::Proceed
        });

        // Escape closes (only while the view is showing).
        let keys = gtk::ShortcutController::new();
        keys.set_scope(gtk::ShortcutScope::Global);
        let w = Rc::downgrade(&np);
        keys.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::CallbackAction::new(move |_, _| match w.upgrade() {
                Some(np) if np.is_fullscreen_open() => {
                    np.close_fullscreen();
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            })),
        ));
        np.view.add_controller(keys);

        // Hand scrolling pauses auto-scroll for a moment.
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let w = Rc::downgrade(&np);
        scroll.connect_scroll(move |_, _, _| {
            if let Some(np) = w.upgrade() {
                np.scroll_anim.pause();
                np.user_scroll_until.set(Some(Instant::now() + USER_SCROLL_HOLD));
            }
            glib::Propagation::Proceed
        });
        np.lyrics_scroll.add_controller(scroll);

        // Narrow layout.
        if let Ok(cond) = adw::BreakpointCondition::parse(NARROW) {
            let bp = adw::Breakpoint::new(cond);
            let w = Rc::downgrade(&np);
            bp.connect_apply(move |_| {
                if let Some(np) = w.upgrade() {
                    np.narrow.set(true);
                    np.relayout();
                }
            });
            let w = Rc::downgrade(&np);
            bp.connect_unapply(move |_| {
                if let Some(np) = w.upgrade() {
                    np.narrow.set(false);
                    np.relayout();
                }
            });
            np.view.add_breakpoint(bp);
        }

        // Mini player: return to the main window.
        let w = Rc::downgrade(&np);
        mini_return.connect_clicked(move |_| {
            if let Some(np) = w.upgrade() {
                if let Some(a) = np.app.upgrade() {
                    a.ui.window.present();
                }
                np.mini.set_visible(false);
            }
        });
        let m = np.mini.clone();
        mini_close.connect_clicked(move |_| m.set_visible(false));

        // Window actions so the play bar / menus / shortcuts can reach both views.
        let act = gio::SimpleAction::new("now-playing", None);
        let w = Rc::downgrade(&np);
        act.connect_activate(move |_, _| {
            if let Some(np) = w.upgrade() {
                np.toggle_fullscreen();
            }
        });
        window.add_action(&act);
        let act = gio::SimpleAction::new("mini-player", None);
        let w = Rc::downgrade(&np);
        act.connect_activate(move |_, _| {
            if let Some(np) = w.upgrade() {
                np.toggle_mini();
            }
        });
        window.add_action(&act);
        if let Some(gapp) = window.application() {
            gapp.set_accels_for_action("win.now-playing", &["F11"]);
            gapp.set_accels_for_action("win.mini-player", &["<Control><Shift>m"]);
        }

        np.sync_from_app();
        np.relayout();
        np
    }

    // ───────────────────────────── full-screen view ─────────────────────────────

    pub fn open_fullscreen(&self) {
        if self.is_fullscreen_open() {
            return;
        }
        self.sync_from_app();
        self.stack.set_transition_type(gtk::StackTransitionType::OverUp);
        self.stack.set_visible_child_name("nowplaying");
        self.close_btn.grab_focus();
        self.start_tick();
        // Jump (no animation) to the current line once the lyrics column has been allocated.
        let w = self.me.clone();
        glib::idle_add_local_once(move || {
            let Some(np) = w.upgrade() else { return };
            np.user_scroll_until.set(None);
            np.update_pos(np.now_ms(), false);
            let rows = np.rows.borrow();
            if let Some(r) = np.cur_line.get().and_then(|i| rows.get(i)) {
                np.scroll_to(&r.row, false);
            }
        });
    }

    pub fn close_fullscreen(&self) {
        if !self.is_fullscreen_open() {
            return;
        }
        self.stop_tick();
        self.stack.set_transition_type(gtk::StackTransitionType::UnderDown);
        self.stack.set_visible_child_name(self.base.get());
    }

    /// Add the small player as a view that can sit under Now Playing.
    pub fn add_base(&self, child: &impl IsA<gtk::Widget>, name: &str) {
        self.stack.add_named(child, Some(name));
    }

    pub fn set_base(&self, name: &'static str) {
        self.base.set(name);
        if !self.is_fullscreen_open() {
            self.stack.set_transition_type(gtk::StackTransitionType::None);
            self.stack.set_visible_child_name(name);
        }
    }

    pub fn toggle_fullscreen(&self) {
        if self.is_fullscreen_open() {
            self.close_fullscreen();
        } else {
            self.open_fullscreen();
        }
    }

    pub fn is_fullscreen_open(&self) -> bool {
        self.stack.visible_child_name().as_deref() == Some("nowplaying")
    }

    // ───────────────────────────── mini player ─────────────────────────────

    pub fn toggle_mini(&self) {
        if self.is_mini_open() {
            self.mini.set_visible(false);
        } else {
            self.sync_from_app();
            self.mini.present();
        }
    }

    pub fn is_mini_open(&self) -> bool {
        self.mini.is_visible()
    }

    // ───────────────────────────── state ─────────────────────────────

    pub fn set_track(&self, t: Option<&TrackInfo>) {
        match t {
            Some(t) => {
                self.title.set_label(&t.name);
                let sub = if t.album.is_empty() { t.artist.clone() } else { format!("{} — {}", t.artist, t.album) };
                self.subtitle.set_label(&sub);
                self.mini_title.set_label(&t.name);
                self.mini_artist.set_label(&t.artist);
                let small = art::sized(&t.artwork_url, 96);
                if self.bg.widget_name() != small.as_str() {
                    art::load_picture(&self.art, &art::sized(&t.artwork_url, 900));
                    art::load_picture(&self.bg, &small);
                    art::load_picture(&self.mini_bg, &small);
                    art::load(&self.mini_art, &art::sized(&t.artwork_url, 160));
                }
                let new_track = self.title.widget_name() != t.id.as_str();
                if new_track {
                    self.title.set_widget_name(&t.id);
                    self.dur.set(t.duration_ms as f64 / 1000.0);
                    self.set_time(0.0, 0.0);
                }
            }
            None => {
                self.title.set_label("Not playing");
                self.subtitle.set_label("");
                self.mini_title.set_label("Not playing");
                self.mini_artist.set_label("");
                art::load_picture(&self.art, "");
                art::load_picture(&self.bg, "");
                art::load_picture(&self.mini_bg, "");
                art::load(&self.mini_art, "");
                self.title.set_widget_name("");
                self.dur.set(0.0);
                self.set_time(0.0, 0.0);
            }
        }
    }

    pub fn set_time(&self, pos: f64, dur: f64) {
        if dur > 0.0 {
            self.dur.set(dur);
        }
        let dur = self.dur.get();
        let pos = pos.max(0.0);
        if (self.seek_adj.upper() - dur.max(1.0)).abs() > 0.5 {
            self.seek_adj.set_upper(dur.max(1.0));
        }
        self.seek_adj.set_value(pos);
        self.pos_label.set_label(&fmt_time(pos));
        self.dur_label.set_label(&if dur > 0.0 { format!("-{}", fmt_time((dur - pos).max(0.0))) } else { fmt_time(0.0) });
        self.mini_progress.set_fraction(if dur > 0.0 { (pos / dur).clamp(0.0, 1.0) } else { 0.0 });
    }

    pub fn set_playing(&self, playing: bool) {
        if !playing {
            // freeze the extrapolated lyric clock where it is
            self.anchor.set((self.now_ms(), Instant::now()));
        } else if !self.playing.get() {
            self.anchor.set((self.anchor.get().0, Instant::now()));
        }
        self.playing.set(playing);
        let icon = play_icon(playing);
        self.play_btn.set_icon_name(icon);
        self.mini_play.set_icon_name(icon);
    }

    pub fn set_lyrics(&self, l: Option<&Lyrics>) {
        while let Some(c) = self.lyrics_box.first_child() {
            self.lyrics_box.remove(&c);
        }
        self.scroll_anim.pause();
        self.lyrics_scroll.vadjustment().set_value(0.0);
        self.rows.borrow_mut().clear();
        self.cur_line.set(None);
        self.cur_word.set(usize::MAX);
        self.user_scroll_until.set(None);
        let l = l.filter(|l| !l.is_empty()).cloned();
        if let Some(l) = &l {
            self.lyrics_box.remove_css_class("np-unsynced");
            if !l.synced {
                self.lyrics_box.add_css_class("np-unsynced");
            }
            let mut rows = self.rows.borrow_mut();
            for line in &l.lines {
                rows.push(self.lyric_row(line, l.synced));
            }
        }
        *self.lyrics.borrow_mut() = l;
        self.relayout();
        let (ms, _) = self.anchor.get();
        self.update_pos(ms, false);
    }

    pub fn set_lyric_pos(&self, ms: u64) {
        // Keep the extrapolated clock monotonic across small jitter; real jumps (seeks) win.
        let est = self.now_ms();
        let ms = if ms < est && est - ms < 600 { est } else { ms };
        self.anchor.set((ms, Instant::now()));
        self.update_pos(ms, true);
    }

    // ───────────────────────────── internals ─────────────────────────────

    fn sync_from_app(&self) {
        let Some(app) = self.app.upgrade() else { return };
        let cur = app.current.borrow().clone();
        if app.duration.get() > 0.0 {
            self.dur.set(app.duration.get());
        }
        self.set_track(cur.as_ref());
        self.set_playing(app.playing.get());
        self.set_time(app.position.get(), app.duration.get());
        let lyr = app.lyrics.borrow().clone();
        if lyr != *self.lyrics.borrow() || (lyr.is_some() && self.rows.borrow().is_empty()) {
            self.anchor.set(((app.position.get().max(0.0) * 1000.0) as u64, Instant::now()));
            self.set_lyrics(lyr.as_ref());
        }
        self.anchor.set(((app.position.get().max(0.0) * 1000.0) as u64, Instant::now()));
    }

    fn now_ms(&self) -> u64 {
        let (ms, at) = self.anchor.get();
        if self.playing.get() { ms + at.elapsed().min(Duration::from_millis(1500)).as_millis() as u64 } else { ms }
    }

    fn has_lyrics(&self) -> bool {
        !self.rows.borrow().is_empty()
    }

    /// Wide: art+controls | lyrics side by side. Narrow: stacked, small art. No lyrics: art alone.
    fn relayout(&self) {
        let lyr = self.has_lyrics();
        let narrow = self.narrow.get();
        self.lyrics_scroll.set_visible(lyr);
        self.body.set_orientation(if narrow { gtk::Orientation::Vertical } else { gtk::Orientation::Horizontal });
        self.body.set_homogeneous(!narrow && lyr);
        self.body.set_spacing(if narrow { 18 } else { 56 });
        self.body.set_margin_start(if narrow { 20 } else { 56 });
        self.body.set_margin_end(if narrow { 20 } else if lyr { 40 } else { 56 });
        self.body.set_margin_bottom(if narrow { 24 } else { 40 });
        let compact = narrow && lyr;
        self.vol_row.set_visible(!compact);
        if narrow {
            self.view.add_css_class("np-narrow");
        } else {
            self.view.remove_css_class("np-narrow");
        }
        self.left.set_vexpand(!compact);
        self.art_clamp.set_vexpand(!compact);
        self.art_frame.set_vexpand(!compact);
        self.art_clamp.set_maximum_size(if compact { 200 } else { 560 });
        self.art_clamp.set_tightening_threshold(if compact { 200 } else { 560 });
        self.art_frame.set_height_request(if compact { 200 } else { -1 });
        self.art_frame.set_margin_bottom(if compact { 16 } else { 28 });
        self.left.set_maximum_size(if lyr && !narrow { 520 } else { 560 });
        if !lyr && !narrow {
            // art alone: keep the column narrow enough that the art stays the hero
            self.left.set_maximum_size(480);
        }
    }

    fn lyric_row(&self, line: &amlite::lyrics::Line, synced: bool) -> LyricRow {
        let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
        row.add_css_class("np-line");
        let text = if line.text.trim().is_empty() && synced { "♪".to_string() } else { line.text.clone() };
        let lbl = gtk::Label::builder()
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .xalign(0.0)
            .use_markup(true)
            .build();
        lbl.set_markup(&glib::markup_escape_text(&text));
        lbl.add_css_class("np-lyric");
        row.append(&lbl);
        if let Some(bg) = line.background.as_deref().filter(|b| !b.trim().is_empty()) {
            let b = gtk::Label::builder().label(bg).wrap(true).xalign(0.0).build();
            b.add_css_class("np-lyric-bg");
            row.append(&b);
        }
        // Duets: the second voice sits on the right, like Apple Music.
        if line.agent.as_deref().is_some_and(|a| a != "v1" && a != "v1000") {
            row.set_halign(gtk::Align::End);
            lbl.set_xalign(1.0);
            lbl.set_justify(gtk::Justification::Right);
            if let Some(b) = row.last_child().and_downcast::<gtk::Label>().filter(|b| b != &lbl) {
                b.set_xalign(1.0);
                b.set_justify(gtk::Justification::Right);
            }
        }
        if synced {
            row.add_css_class("np-seekable");
            row.set_cursor_from_name(Some("pointer"));
            let start = line.start_ms as f64 / 1000.0;
            let me = self.me.clone();
            let click = gtk::GestureClick::new();
            click.connect_released(move |g, _, _, _| {
                g.set_state(gtk::EventSequenceState::Claimed);
                let Some(np) = me.upgrade() else { return };
                // a click on a line means "follow the music again"
                np.user_scroll_until.set(None);
                if let Some(a) = np.app.upgrade() {
                    a.engine.send(json!({"cmd": "seek", "position": start}));
                }
            });
            row.add_controller(click);
        }
        self.lyrics_box.append(&row);
        LyricRow { row, label: lbl, text, words: line.words.clone() }
    }

    /// Highlight the line at `ms` (and its sung words); scroll to it when it changes.
    fn update_pos(&self, ms: u64, animate: bool) {
        let idx = match self.lyrics.borrow().as_ref() {
            Some(l) if l.synced => l.line_at(ms),
            _ => return,
        };
        let rows = self.rows.borrow();
        if idx != self.cur_line.get() || rows.is_empty() {
            if let Some(old) = self.cur_line.get().and_then(|i| rows.get(i)) {
                old.row.remove_css_class("np-current");
                if !old.words.is_empty() {
                    old.label.set_markup(&glib::markup_escape_text(&old.text));
                }
            }
            // past lines are a touch dimmer than upcoming ones
            let split = idx.unwrap_or_else(|| {
                self.lyrics.borrow().as_ref().and_then(|l| l.line_at_or_before(ms)).map_or(0, |i| i + 1)
            });
            for (i, r) in rows.iter().enumerate() {
                if i < split {
                    r.row.add_css_class("np-past");
                } else {
                    r.row.remove_css_class("np-past");
                }
            }
            self.cur_line.set(idx);
            self.cur_word.set(usize::MAX);
            if let Some(i) = idx {
                rows[i].row.remove_css_class("np-past");
                rows[i].row.add_css_class("np-current");
                self.scroll_to(&rows[i].row, animate);
            }
        }
        if let Some(r) = idx.and_then(|i| rows.get(i)).filter(|r| !r.words.is_empty()) {
            self.update_words(r, ms);
        }
    }

    fn update_words(&self, r: &LyricRow, ms: u64) {
        let k = r.words.partition_point(|w| w.start_ms <= ms);
        if k != self.cur_word.get() {
            self.cur_word.set(k);
            r.label.set_markup(&word_markup(&r.words, k));
        }
    }

    /// Per-frame word progress between the ≤ 4 Hz position updates (only while open).
    fn start_tick(&self) {
        if self.tick.borrow().is_some() {
            return;
        }
        let me = self.me.clone();
        let id = self.view.add_tick_callback(move |_, _| {
            let Some(np) = me.upgrade() else { return glib::ControlFlow::Break };
            if np.playing.get() {
                let ms = np.now_ms();
                let rows = np.rows.borrow();
                if let Some(r) = np.cur_line.get().and_then(|i| rows.get(i)).filter(|r| !r.words.is_empty()) {
                    np.update_words(r, ms);
                }
            }
            glib::ControlFlow::Continue
        });
        *self.tick.borrow_mut() = Some(id);
    }

    fn stop_tick(&self) {
        if let Some(id) = self.tick.borrow_mut().take() {
            id.remove();
        }
    }

    /// Put `row` about 35% from the top of the lyrics column.
    fn scroll_to(&self, row: &gtk::Box, animate: bool) {
        if animate && self.user_scroll_until.get().is_some_and(|t| Instant::now() < t) {
            return;
        }
        self.user_scroll_until.set(None);
        let Some(p) = row.compute_point(&self.lyrics_box, &gtk::graphene::Point::new(0.0, 0.0)) else { return };
        let adj = self.lyrics_scroll.vadjustment();
        if adj.page_size() <= 0.0 {
            return;
        }
        let y = p.y() as f64 + self.lyrics_box.margin_top() as f64;
        let target = (y - adj.page_size() * 0.35).clamp(0.0, (adj.upper() - adj.page_size()).max(0.0));
        self.scroll_anim.pause();
        if animate && self.is_fullscreen_open() {
            self.scroll_anim.set_value_from(adj.value());
            self.scroll_anim.set_value_to(target);
            self.scroll_anim.reset();
            self.scroll_anim.play();
        } else {
            adj.set_value(target);
        }
    }
}
