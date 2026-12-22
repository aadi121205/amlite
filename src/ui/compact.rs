//! The small-window view: art, the current lyric line, transport and up next in one column.
//! Labels, icons and sliders mirror the play bar's, so there is no second copy of the state.

use adw::prelude::*;
use gtk::glib;
use serde_json::json;

use amlite::model::TrackInfo;

use super::App;
use crate::art;

/// Height from which the art sits above the title instead of beside it.
const TALL: i32 = 720;

pub struct Compact {
    pub view: adw::ToolbarView,
    pub queue_list: gtk::ListBox,
    pub lyric: gtk::Label,
    hero: gtk::Box,
    art: gtk::Image,
    title: gtk::Label,
    artist: gtk::Label,
}

fn mirror(from: &impl IsA<glib::Object>, to: &impl IsA<glib::Object>, property: &str) {
    from.bind_property(property, to, property).sync_create().build();
}

fn line(classes: &[&str]) -> gtk::Label {
    gtk::Label::builder()
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .max_width_chars(1) // never widens the window
        .hexpand(true)
        .css_classes(classes.to_vec())
        .build()
}

impl Compact {
    pub fn new(app: &App) -> Compact {
        let ui = &app.ui;
        let library = gtk::Button::builder()
            .icon_name("view-list-symbolic")
            .tooltip_text("Library")
            .action_name("win.library")
            .build();
        let header = adw::HeaderBar::new();
        header.pack_start(&library);
        header.set_title_widget(Some(&gtk::Box::new(gtk::Orientation::Horizontal, 0)));

        let art = gtk::Image::builder().overflow(gtk::Overflow::Hidden).css_classes(["header-art"]).build();
        let title = line(&["title-3"]);
        let artist = line(&["track-sub"]);
        mirror(&ui.now_title, &title, "label");
        mirror(&ui.now_artist, &artist, "label");
        let names = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).hexpand(true).build();
        names.append(&title);
        names.append(&artist);
        let hero = gtk::Box::builder().spacing(12).build();
        hero.append(&art);
        hero.append(&names);

        let lyric = line(&["compact-lyric"]);
        lyric.set_wrap(true);
        lyric.set_lines(2);
        lyric.set_justify(gtk::Justification::Center);

        let pos = gtk::Label::builder().width_chars(5).css_classes(["time-label"]).build();
        let dur = gtk::Label::builder().width_chars(5).css_classes(["time-label"]).build();
        mirror(&ui.pos_label, &pos, "label");
        mirror(&ui.dur_label, &dur, "label");
        let seek = gtk::Scale::new(gtk::Orientation::Horizontal, Some(&ui.seek_adj));
        seek.set_hexpand(true);
        let engine = app.engine.clone();
        seek.connect_change_value(move |_, _, v| {
            engine.send(json!({"cmd": "seek", "position": v.max(0.0)}));
            glib::Propagation::Proceed
        });
        let seek_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        seek_row.append(&pos);
        seek_row.append(&seek);
        seek_row.append(&dur);

        let transport = gtk::Box::builder().spacing(18).halign(gtk::Align::Center).build();
        let button = |icon: &str, tooltip: &str, cmd: &'static str, class: &str| {
            let b = gtk::Button::builder().icon_name(icon).tooltip_text(tooltip).css_classes(["circular", class]).build();
            let engine = app.engine.clone();
            b.connect_clicked(move |_| engine.send(json!({"cmd": cmd})));
            transport.append(&b);
            b
        };
        button("media-skip-backward-symbolic", "Previous", "previous", "flat");
        let play = button("media-playback-start-symbolic", "Play / Pause", "toggle", "suggested-action");
        button("media-skip-forward-symbolic", "Next", "next", "flat");
        mirror(&ui.play_button, &play, "icon-name");

        let queue_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .valign(gtk::Align::Start)
            .css_classes(["boxed-list", "compact-list"])
            .build();
        queue_list.set_placeholder(Some(&gtk::Label::builder().label("Nothing up next").css_classes(["dim-label"]).margin_top(8).margin_bottom(8).build()));
        let queue_margin = gtk::Box::builder().orientation(gtk::Orientation::Vertical).margin_start(2).margin_end(2).margin_bottom(8).build();
        queue_margin.append(&queue_list);
        let queue_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&queue_margin)
            .build();

        let body = gtk::Box::builder().orientation(gtk::Orientation::Vertical).spacing(6).margin_start(12).margin_end(12).build();
        body.append(&hero);
        body.append(&lyric);
        body.append(&seek_row);
        body.append(&transport);
        body.append(&gtk::Label::builder().label("Up Next").xalign(0.0).css_classes(["heading"]).build());
        body.append(&queue_scroll);

        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&adw::Clamp::builder().maximum_size(480).child(&body).build()));

        let compact = Compact { view, queue_list, lyric, hero, art, title, artist };
        compact.set_track(app.current.borrow().as_ref());
        compact.set_height(0);
        compact
    }

    pub fn set_track(&self, t: Option<&TrackInfo>) {
        art::load(&self.art, &t.map_or(String::new(), |t| art::sized(&t.artwork_url, 512)));
    }

    /// Tall windows get big centred art; short ones keep it beside the title.
    pub fn set_height(&self, height: i32) {
        let tall = height >= TALL;
        self.hero.set_orientation(if tall { gtk::Orientation::Vertical } else { gtk::Orientation::Horizontal });
        self.art.set_pixel_size(if tall { 220 } else { 72 });
        for l in [&self.title, &self.artist] {
            l.set_xalign(if tall { 0.5 } else { 0.0 });
        }
    }
}
