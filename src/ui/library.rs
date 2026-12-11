//! Library editing from the UI: the song "⋯" menu (play next/later, station, go to
//! album/artist, add to library / playlist, love / dislike) and the same actions for
//! albums and playlists.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use serde_json::{json, Value};

use amlite::model::TrackInfo;

use super::App;

/// Rating of an item: 1 = loved, -1 = disliked, 0 = none.
pub type Rating = i64;

/// Ratings endpoint type for an API resource type.
pub fn rating_type(resource_type: &str) -> &'static str {
    match resource_type {
        "library-songs" => "library-songs",
        "albums" => "albums",
        "library-albums" => "library-albums",
        "playlists" => "playlists",
        "library-playlists" => "library-playlists",
        _ => "songs",
    }
}

impl App {
    /// Catalog song resource for a track (library songs are looked up by their catalog id),
    /// with its albums and artists.
    pub(super) async fn catalog_song(&self, t: &TrackInfo) -> Option<Value> {
        let id = t.catalog_or_id().to_string();
        if id.starts_with("i.") {
            // Library-only song (uploaded or not in this storefront): ask the library.
            let v = self.engine.api(&format!("/v1/me/library/songs/{id}/catalog"), json!({"include": "albums,artists"})).await.ok()?;
            return v.pointer("/data/0").cloned();
        }
        let v = self
            .engine
            .api(&format!("/v1/catalog/{{{{storefrontId}}}}/songs/{id}"), json!({"include": "albums,artists"}))
            .await
            .ok()?;
        v.pointer("/data/0").cloned()
    }

    /// Open the artist of a track (catalog artist; looked up when the track doesn't carry it).
    pub(super) fn open_track_artist(self: &Rc<Self>, t: &TrackInfo) {
        if !t.artist_id.is_empty() && !t.artist_id.starts_with("r.") {
            return self.open_artist(&t.artist_id, &t.artist);
        }
        let (this, t) = (self.clone(), t.clone());
        glib::spawn_future_local(async move {
            let song = this.catalog_song(&t).await;
            match song.as_ref().and_then(|s| s.pointer("/relationships/artists/data/0/id")).and_then(Value::as_str) {
                Some(id) => this.open_artist(id, &t.artist),
                None => this.toast(&format!("Couldn't find the artist “{}” in Apple Music", t.artist)),
            }
        });
    }

    /// Open the album of a track (library album, catalog album, or looked up).
    pub(super) fn open_track_album(self: &Rc<Self>, t: &TrackInfo) {
        if !t.album_id.is_empty() {
            return self.open_container("album", &t.album_id, t.album_id.starts_with("l."));
        }
        let (this, t) = (self.clone(), t.clone());
        glib::spawn_future_local(async move {
            let song = this.catalog_song(&t).await;
            match song.as_ref().and_then(|s| s.pointer("/relationships/albums/data/0/id")).and_then(Value::as_str) {
                Some(id) => this.open_container("album", id, id.starts_with("l.")),
                None => this.toast(&format!("Couldn't find the album of “{}”", t.name)),
            }
        });
    }

    /// Start an Apple Music station seeded from a song / artist / album / playlist.
    pub(super) fn start_station(self: &Rc<Self>, kind: &str, id: &str, name: &str) {
        let this = self.clone();
        let (kind, id, name) = (kind.to_string(), id.to_string(), name.to_string());
        self.toast(&format!("Starting a station from “{name}”"));
        glib::spawn_future_local(async move {
            if let Err(e) = this.engine.request(json!({"cmd": "startStation", "kind": kind, "ids": [id]})).await {
                this.toast(&format!("Couldn't start the station: {e}"));
            }
        });
    }

    /// Add catalog items to the library: `kind` = songs | albums | playlists.
    pub(super) fn add_to_library(self: &Rc<Self>, kind: &str, id: &str, name: &str) {
        if id.starts_with("i.") || id.starts_with("l.") || id.starts_with("p.") {
            return self.toast(&format!("“{name}” is already in your library"));
        }
        let this = self.clone();
        let (param, id, name) = (format!("ids[{kind}]"), id.to_string(), name.to_string());
        glib::spawn_future_local(async move {
            let mut params = serde_json::Map::new();
            params.insert(param, json!(id));
            match this.engine.api_with("POST", "/v1/me/library", Value::Object(params), Value::Null).await {
                Ok(_) => {
                    this.toast(&format!("Added “{name}” to your library"));
                    if kind_is_playlist(&id) {
                        this.load_sidebar_playlists();
                    }
                }
                Err(e) => this.toast(&format!("Couldn't add “{name}”: {e}")),
            }
        });
    }

    /// Append a song to one of the user's library playlists.
    pub(super) fn add_to_playlist(self: &Rc<Self>, t: &TrackInfo, playlist_id: &str, playlist_name: &str) {
        let this = self.clone();
        let (song_ty, song_id) =
            if t.catalog_id.is_empty() && t.id.starts_with("i.") { ("library-songs", t.id.clone()) } else { ("songs", t.catalog_or_id().to_string()) };
        let (pid, pname, name) = (playlist_id.to_string(), playlist_name.to_string(), t.name.clone());
        glib::spawn_future_local(async move {
            let body = json!({"data": [{"id": song_id, "type": song_ty}]});
            match this.engine.api_with("POST", &format!("/v1/me/library/playlists/{pid}/tracks"), json!({}), body).await {
                Ok(_) => this.toast(&format!("Added “{name}” to {pname}")),
                Err(e) => this.toast(&format!("Couldn't add to {pname}: {e}")),
            }
        });
    }

    /// Ask for a name, create a library playlist (optionally with a first song), refresh the sidebar.
    pub(super) fn new_playlist_dialog(self: &Rc<Self>, first: Option<TrackInfo>) {
        let entry = adw::EntryRow::builder().title("Playlist name").build();
        let group = adw::PreferencesGroup::new();
        group.add(&entry);
        let dialog = adw::AlertDialog::builder()
            .heading("New Playlist")
            .body(match &first {
                Some(t) => format!("“{}” will be its first song.", t.name),
                None => String::new(),
            })
            .extra_child(&group)
            .default_response("create")
            .close_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", "Cancel"), ("create", "Create")]);
        dialog.set_response_appearance("create", adw::ResponseAppearance::Suggested);
        dialog.set_response_enabled("create", false);
        let d = dialog.clone();
        entry.connect_changed(move |e| d.set_response_enabled("create", !e.text().trim().is_empty()));
        let d = dialog.clone();
        entry.connect_entry_activated(move |e| {
            if !e.text().trim().is_empty() {
                d.emit_by_name::<()>("response", &[&"create"]);
            }
        });
        let (this, entry2) = (self.clone(), entry.clone());
        dialog.connect_response(Some("create"), move |_, _| {
            let entry = &entry2;
            let name = entry.text().trim().to_string();
            let tracks: Vec<Value> = first
                .iter()
                .map(|t| {
                    if t.catalog_id.is_empty() && t.id.starts_with("i.") {
                        json!({"id": t.id, "type": "library-songs"})
                    } else {
                        json!({"id": t.catalog_or_id(), "type": "songs"})
                    }
                })
                .collect();
            let this = this.clone();
            glib::spawn_future_local(async move {
                let body = json!({"attributes": {"name": name}, "relationships": {"tracks": {"data": tracks}}});
                match this.engine.api_with("POST", "/v1/me/library/playlists", json!({}), body).await {
                    Ok(_) => {
                        this.toast(&format!("Created playlist “{name}”"));
                        this.load_sidebar_playlists();
                    }
                    Err(e) => this.toast(&format!("Couldn't create the playlist: {e}")),
                }
            });
        });
        dialog.present(Some(&self.ui.window));
        entry.grab_focus();
    }

    /// Current rating of an item (0 when unrated or unknown).
    pub(super) async fn rating(&self, ty: &str, id: &str) -> Rating {
        match self.engine.api(&format!("/v1/me/ratings/{ty}/{id}"), json!({})).await {
            Ok(v) => v.pointer("/data/0/attributes/value").and_then(Value::as_i64).unwrap_or(0),
            Err(_) => 0,
        }
    }

    /// Set (1 / -1) or clear (0) a rating. Returns whether it worked.
    pub(super) async fn set_rating(&self, ty: &str, id: &str, value: Rating) -> bool {
        let path = format!("/v1/me/ratings/{ty}/{id}");
        let res = if value == 0 {
            self.engine.api_with("DELETE", &path, json!({}), Value::Null).await
        } else {
            self.engine.api_with("PUT", &path, json!({}), json!({"type": "rating", "attributes": {"value": value}})).await
        };
        match res {
            Ok(_) => true,
            Err(e) => {
                self.toast(&format!("Couldn't update the rating: {e}"));
                false
            }
        }
    }

    /// The "⋯" button of a song row. The menu is built when it opens (rows are many).
    pub(super) fn song_menu_button(self: &Rc<Self>, t: &TrackInfo) -> gtk::MenuButton {
        let mb = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text("More")
            .css_classes(["flat"])
            .build();
        let (this, t) = (self.clone(), t.clone());
        mb.set_create_popup_func(move |mb| {
            let pop = this.song_menu(&t);
            mb.set_popover(Some(&pop));
        });
        mb
    }

    fn song_menu(self: &Rc<Self>, t: &TrackInfo) -> gtk::Popover {
        let col = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let pop = gtk::Popover::builder().child(&col).css_classes(["menu"]).build();
        let item = |label: &str, f: Box<dyn Fn()>| {
            let b = gtk::Button::builder().label(label).css_classes(["flat", "menu-item"]).build();
            if let Some(l) = b.child().and_downcast::<gtk::Label>() {
                l.set_xalign(0.0);
            }
            let p = pop.clone();
            b.connect_clicked(move |_| {
                p.popdown();
                f();
            });
            col.append(&b);
            b
        };
        let sep = || col.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

        for (label, cmd) in [("Play Next", "playNext"), ("Play Later", "playLater")] {
            let (e, id) = (self.engine.clone(), t.id.clone());
            item(label, Box::new(move || e.send(json!({"cmd": cmd, "ids": [id.clone()]}))));
        }
        let (a, tt) = (self.clone(), t.clone());
        item("Start Station", Box::new(move || a.start_station("song", tt.catalog_or_id(), &tt.name)));
        sep();
        let (a, tt) = (self.clone(), t.clone());
        item("Go to Album", Box::new(move || a.open_track_album(&tt)));
        let (a, tt) = (self.clone(), t.clone());
        item("Go to Artist", Box::new(move || a.open_track_artist(&tt)));
        sep();
        if !t.id.starts_with("i.") {
            let (a, tt) = (self.clone(), t.clone());
            item("Add to Library", Box::new(move || a.add_to_library("songs", tt.catalog_or_id(), &tt.name)));
        }
        // "Add to Playlist" submenu: a second page in the same popover.
        let sub = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::SlideLeftRight)
            .vhomogeneous(false)
            .hhomogeneous(false)
            .interpolate_size(true)
            .build();
        // Opens the playlists page of this popover (doesn't close the menu).
        let addpl = gtk::Button::builder().label("Add to Playlist…").css_classes(["flat", "menu-item"]).build();
        if let Some(l) = addpl.child().and_downcast::<gtk::Label>() {
            l.set_xalign(0.0);
        }
        let s2 = stack.clone();
        addpl.connect_clicked(move |_| s2.set_visible_child_name("playlists"));
        col.append(&addpl);
        sep();
        let love = item("Love", Box::new(|| {}));
        let dislike = item("Suggest Less", Box::new(|| {}));
        let rating = Rc::new(std::cell::Cell::new(0i64));
        let (ty, rid) = (if t.catalog_id.is_empty() && t.id.starts_with("i.") { "library-songs" } else { "songs" }, t.catalog_or_id().to_string());
        let set_labels = {
            let (love, dislike) = (love.clone(), dislike.clone());
            move |r: i64| {
                love.set_label(if r == 1 { "Loved ✓ (undo)" } else { "Love" });
                dislike.set_label(if r == -1 { "Suggesting Less ✓ (undo)" } else { "Suggest Less" });
                for b in [&love, &dislike] {
                    if let Some(l) = b.child().and_downcast::<gtk::Label>() {
                        l.set_xalign(0.0);
                    }
                }
            }
        };
        for (btn, val) in [(&love, 1i64), (&dislike, -1i64)] {
            let (a, rating, rid, set_labels) = (self.clone(), rating.clone(), rid.clone(), set_labels.clone());
            btn.connect_clicked(move |_| {
                let new = if rating.get() == val { 0 } else { val };
                let (a, rating, rid, set_labels) = (a.clone(), rating.clone(), rid.clone(), set_labels.clone());
                glib::spawn_future_local(async move {
                    if a.set_rating(ty, &rid, new).await {
                        a.note_rating(ty, &rid);
                        rating.set(new);
                        set_labels(new);
                        a.toast(match new {
                            1 => "Loved",
                            -1 => "Apple Music will suggest less like this",
                            _ => "Rating removed",
                        });
                    }
                });
            });
        }
        // Show the current rating once known.
        let (a, rating2, sl) = (self.clone(), rating.clone(), set_labels.clone());
        glib::spawn_future_local(async move {
            let r = a.rating(ty, &rid).await;
            rating2.set(r);
            sl(r);
        });

        // Playlists page
        let back = gtk::Button::builder().label("‹ Back").css_classes(["flat", "menu-item"]).build();
        let s3 = stack.clone();
        back.connect_clicked(move |_| s3.set_visible_child_name("main"));
        sub.append(&back);
        sub.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let (a, tt, p) = (self.clone(), t.clone(), pop.clone());
        let newb = gtk::Button::builder().label("New Playlist…").css_classes(["flat", "menu-item"]).build();
        newb.connect_clicked(move |_| {
            p.popdown();
            a.new_playlist_dialog(Some(tt.clone()));
        });
        sub.append(&newb);
        let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
        for (pid, pname) in self.library_playlists.borrow().iter().filter(|(pid, _)| pid.starts_with("p.")) {
            let b = gtk::Button::builder().label(pname).css_classes(["flat", "menu-item"]).build();
            if let Some(l) = b.child().and_downcast::<gtk::Label>() {
                l.set_xalign(0.0);
                l.set_ellipsize(gtk::pango::EllipsizeMode::End);
                l.set_max_width_chars(28);
            }
            let (a, tt, p, pid, pname) = (self.clone(), t.clone(), pop.clone(), pid.clone(), pname.clone());
            b.connect_clicked(move |_| {
                p.popdown();
                a.add_to_playlist(&tt, &pid, &pname);
            });
            list.append(&b);
        }
        let sc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(320)
            .child(&list)
            .build();
        sub.append(&sc);

        // Move the main items into the stack's first page.
        pop.set_child(None::<&gtk::Widget>);
        stack.add_named(&col, Some("main"));
        stack.add_named(&sub, Some("playlists"));
        pop.set_child(Some(&stack));
        let s4 = stack.clone();
        pop.connect_closed(move |_| s4.set_visible_child_name("main"));
        pop
    }

    /// Header buttons of an album / playlist page: add to library + love.
    pub(super) fn update_list_actions(self: &Rc<Self>, resource: &Value) {
        let id = resource["id"].as_str().unwrap_or("").to_string();
        let ty = resource["type"].as_str().unwrap_or("").to_string();
        let name = resource.pointer("/attributes/name").and_then(Value::as_str).unwrap_or("").to_string();
        let in_library = ty.starts_with("library-");
        let ui = &self.ui;
        ui.list_add.set_visible(!in_library && !id.is_empty());
        ui.list_love.set_visible(!id.is_empty());
        ui.list_love.set_active(false);
        *self.list_resource.borrow_mut() = Some((ty.clone(), id.clone(), name));
        if id.is_empty() {
            return;
        }
        let (this, page) = (self.clone(), self.page_gen.get());
        glib::spawn_future_local(async move {
            let r = this.rating(rating_type(&ty), &id).await;
            if this.page_gen.get() == page {
                this.list_love_syncing.set(true);
                this.ui.list_love.set_active(r == 1);
                this.list_love_syncing.set(false);
            }
        });
    }

    pub(super) fn connect_list_actions(self: &Rc<Self>) {
        let t = self.clone();
        self.ui.list_add.connect_clicked(move |_| {
            let Some((ty, id, name)) = t.list_resource.borrow().clone() else { return };
            let kind = if ty.contains("album") { "albums" } else { "playlists" };
            t.add_to_library(kind, &id, &name);
        });
        let t = self.clone();
        self.ui.list_love.connect_toggled(move |b| {
            if t.list_love_syncing.get() {
                return;
            }
            let Some((ty, id, _)) = t.list_resource.borrow().clone() else { return };
            let (t2, on, b) = (t.clone(), b.is_active(), b.clone());
            glib::spawn_future_local(async move {
                if !t2.set_rating(rating_type(&ty), &id, if on { 1 } else { 0 }).await {
                    t2.list_love_syncing.set(true);
                    b.set_active(!on);
                    t2.list_love_syncing.set(false);
                } else {
                    t2.toast(if on { "Loved" } else { "Rating removed" });
                }
            });
        });
    }
}

/// Library playlist ids start with `p.`, catalog ones with `pl.`.
fn kind_is_playlist(id: &str) -> bool {
    id.starts_with("pl.")
}
