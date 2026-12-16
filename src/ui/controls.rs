//! Keyboard shortcuts, the sleep timer, resuming the last session, and the accent colour
//! taken from the playing song's artwork.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use serde_json::json;

use amlite::model::TrackInfo;
use amlite::session::Session;

use super::{unix_now, App};
use crate::art;

/// (accelerator, description) for the shortcuts dialog; the actions are bound in `connect_shortcuts`.
const SHORTCUTS: &[(&str, &str)] = &[
    ("space", "Play / pause"),
    ("<Control>Right", "Next song"),
    ("<Control>Left", "Previous song"),
    ("<Shift>Right", "Forward 10 seconds"),
    ("<Shift>Left", "Back 10 seconds"),
    ("<Control>Up", "Volume up"),
    ("<Control>Down", "Volume down"),
    ("<Control>f", "Search"),
    ("<Control>l", "Lyrics panel"),
    ("<Control>u", "Queue panel"),
    ("F11", "Full-screen Now Playing (Escape closes it)"),
    ("<Control><Shift>m", "Mini player"),
    ("<Alt>Left", "Back"),
    ("<Control>comma", "Settings"),
    ("<Control>question", "Keyboard shortcuts"),
    ("<Control>q", "Quit"),
];

impl App {
    pub(super) fn connect_shortcuts(self: &Rc<Self>) {
        let ctl = gtk::ShortcutController::new();
        // Bubble phase: a focused text entry gets Space / arrows first.
        ctl.set_scope(gtk::ShortcutScope::Managed);
        let add = |accel: &str, f: fn(&Rc<App>)| {
            let t = self.clone();
            let action = gtk::CallbackAction::new(move |_, _| {
                f(&t);
                glib::Propagation::Stop
            });
            ctl.add_shortcut(gtk::Shortcut::new(gtk::ShortcutTrigger::parse_string(accel), Some(action)));
        };
        add("space", |a| a.engine.send(json!({"cmd": "toggle"})));
        add("<Control>Right", |a| a.engine.send(json!({"cmd": "next"})));
        add("<Control>Left", |a| a.engine.send(json!({"cmd": "previous"})));
        add("<Shift>Right", |a| a.seek_by(10.0));
        add("<Shift>Left", |a| a.seek_by(-10.0));
        add("<Control>Up", |a| a.ui.volume_adj.set_value((a.ui.volume_adj.value() + 0.05).min(1.0)));
        add("<Control>Down", |a| a.ui.volume_adj.set_value((a.ui.volume_adj.value() - 0.05).max(0.0)));
        add("<Control>f", |a| a.navigate("search"));
        add("<Control>l", |a| a.ui.lyrics_toggle.set_active(!a.ui.lyrics_toggle.is_active()));
        add("<Control>u", |a| a.ui.queue_toggle.set_active(!a.ui.queue_toggle.is_active()));
        add("<Alt>Left", |a| a.go_back());
        add("<Control>question", |a| a.show_shortcuts());
        self.ui.window.add_controller(ctl);
    }

    fn seek_by(&self, delta: f64) {
        let dur = self.duration.get();
        let mut p = (self.position.get() + delta).max(0.0);
        if dur > 0.0 {
            p = p.min(dur - 1.0);
        }
        self.engine.send(json!({"cmd": "seek", "position": p}));
    }

    /// A simple dialog listing the shortcuts.
    pub(super) fn show_shortcuts(self: &Rc<Self>) {
        let group = adw::PreferencesGroup::new();
        for (accel, what) in SHORTCUTS {
            let row = adw::ActionRow::builder().title(*what).build();
            let text = gtk::accelerator_parse(*accel)
                .map(|(k, m)| gtk::accelerator_get_label(k, m).to_string())
                .unwrap_or_else(|| accel.to_string());
            let lbl = gtk::Label::builder().label(text).valign(gtk::Align::Center).css_classes(["dim-label", "monospace"]).build();
            row.add_suffix(&lbl);
            group.add(&row);
        }
        let page = adw::PreferencesPage::new();
        page.add(&group);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        view.set_content(Some(&page));
        let dialog = adw::Dialog::builder()
            .title("Keyboard Shortcuts")
            .content_width(460)
            .content_height(620)
            .child(&view)
            .build();
        dialog.present(Some(&self.ui.window));
    }

    // ───────────── sleep timer ─────────────

    /// `app.sleep` (string state: off | 15 | 30 | 45 | 60 | end) — pause after a while or at
    /// the end of the current song.
    pub(super) fn add_sleep_action(self: &Rc<Self>, app: &adw::Application) {
        let action = gio::SimpleAction::new_stateful("sleep", Some(glib::VariantTy::STRING), &"off".to_variant());
        let t = self.clone();
        action.connect_activate(move |a, param| {
            let Some(v) = param.and_then(|p| p.get::<String>()) else { return };
            a.set_state(&v.to_variant());
            t.set_sleep(&v);
        });
        app.add_action(&action);
    }

    fn set_sleep(self: &Rc<Self>, v: &str) {
        if let Some(id) = self.sleep_source.borrow_mut().take() {
            id.remove();
        }
        self.sleep_end_of_song.set(false);
        match v {
            "off" => self.toast("Sleep timer off"),
            "end" => {
                self.sleep_end_of_song.set(true);
                self.toast("Playback will stop at the end of this song");
            }
            mins => {
                let Ok(m) = mins.parse::<u32>() else { return };
                let t = self.clone();
                let id = glib::timeout_add_seconds_local_once(m * 60, move || {
                    t.sleep_source.borrow_mut().take();
                    t.sleep_fired();
                });
                *self.sleep_source.borrow_mut() = Some(id);
                self.toast(&format!("Playback will stop in {m} minutes"));
            }
        }
        self.send_stop_after_current();
    }

    /// "End of song" must also stop the engine from mixing into the next one.
    pub(super) fn send_stop_after_current(&self) {
        if self.engine_ready.get() && !self.needs_token.get() {
            self.engine.send(json!({"cmd": "setStopAfterCurrent", "on": self.sleep_end_of_song.get()}));
        }
    }

    /// The timer ran out (or the song ended): pause, reset the menu to Off.
    pub(super) fn sleep_fired(self: &Rc<Self>) {
        self.sleep_end_of_song.set(false);
        self.engine.send(json!({"cmd": "pause"}));
        self.send_stop_after_current();
        if let Some(a) = self.ui.window.application().and_then(|a| a.lookup_action("sleep")).and_downcast::<gio::SimpleAction>() {
            a.set_state(&"off".to_variant());
        }
        self.toast("Sleep timer: playback paused");
    }

    // ───────────── resume the last session ─────────────

    /// Remember the queue (ids are cached from the engine whenever the track changes).
    pub(super) fn save_session(&self) {
        if self.mock || !self.authorized.get() {
            return;
        }
        let ids = self.session_ids.borrow().clone();
        let Some(cur) = self.current.borrow().clone() else { return };
        if ids.is_empty() {
            return;
        }
        let index = ids.iter().position(|i| *i == cur.id).unwrap_or(self.queue_pos.get().max(0) as usize);
        let s = Session {
            kind: "songs".into(),
            ids,
            index,
            position: self.position.get(),
            track_id: cur.id.clone(),
            saved_unix: 0,
        };
        let _ = s.save();
        self.session_saved_at.set(unix_now());
    }

    /// Cache the queue's ids (for saving the session) after a track change.
    pub(super) fn cache_session_queue(self: &Rc<Self>) {
        if self.mock {
            return;
        }
        let t = self.clone();
        glib::spawn_future_local(async move {
            if let Ok(v) = t.engine.request(json!({"cmd": "getQueue"})).await {
                let ids: Vec<String> = v["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|i| i["id"].as_str().map(String::from))
                    .collect();
                *t.session_ids.borrow_mut() = ids;
                t.save_session();
            }
        });
    }

    /// Once per run, after sign-in: put the last queue back, paused at the saved position.
    pub(super) fn maybe_restore_session(self: &Rc<Self>) {
        if self.mock || self.session_restored.replace(true) || self.current.borrow().is_some() {
            return;
        }
        let Some(s) = Session::load() else { return };
        let t = self.clone();
        glib::spawn_future_local(async move {
            let cmd = json!({"cmd": "setQueue", "kind": "songs", "ids": s.ids, "startIndex": s.index,
                             "startTime": s.position, "paused": true});
            if let Err(e) = t.engine.request(cmd).await {
                eprintln!("[session] couldn't restore the last queue: {e}");
            }
        });
    }

    // ───────────── accent colour from artwork ─────────────

    /// Recolour the accent from the track's artwork, or fall back to GNOME's own accent.
    /// The override lives in an app-local CSS provider: it never touches the desktop setting.
    pub(super) fn update_accent(self: &Rc<Self>, t: Option<&TrackInfo>) {
        let enabled = self.cfg.borrow().ui.artwork_accent;
        let Some(t) = t.filter(|_| enabled) else {
            self.accent_css.load_from_string("");
            return;
        };
        let (this, url, id) = (self.clone(), art::sized(&t.artwork_url, 64), t.id.clone());
        glib::spawn_future_local(async move {
            let Some(tex) = art::texture(&url).await else { return };
            if this.current.borrow().as_ref().map(|c| c.id.as_str()) != Some(id.as_str()) {
                return;
            }
            let mut dl = gdk::TextureDownloader::new(&tex);
            dl.set_format(gdk::MemoryFormat::R8g8b8a8);
            let (bytes, stride) = dl.download_bytes();
            let (w, h) = (tex.width() as usize, tex.height() as usize);
            let css = amlite::palette::accent_from_rgba(&bytes, w, h, stride, true)
                .map(|c| amlite::palette::css(c, adw::StyleManager::default().is_dark()))
                .unwrap_or_default();
            this.accent_css.load_from_string(&css);
        });
    }

    pub(super) fn install_accent_provider(self: &Rc<Self>) {
        gtk::style_context_add_provider_for_display(
            &gtk::prelude::WidgetExt::display(&self.ui.window),
            &self.accent_css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 2,
        );
        // Re-derive the colour when the system switches between light and dark.
        let t = self.clone();
        adw::StyleManager::default().connect_dark_notify(move |_| {
            let cur = t.current.borrow().clone();
            t.update_accent(cur.as_ref());
        });
    }
}
