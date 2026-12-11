//! Artist page: photo, name, play / shuffle / station, top songs, latest release, albums,
//! singles & EPs, and similar artists (one `artists/{id}?views=…` request).

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use serde_json::{json, Value};

use amlite::model::TrackInfo;

use super::App;
use crate::art;

const VIEWS: &str = "top-songs,latest-release,full-albums,singles,similar-artists";

impl App {
    /// Open an artist page (remembering the current page for Back).
    pub(super) fn open_artist(self: &Rc<Self>, id: &str, name: &str) {
        self.push_nav();
        self.show_artist(id, name);
    }

    fn show_artist(self: &Rc<Self>, id: &str, name: &str) {
        let (i, n) = (id.to_string(), name.to_string());
        self.set_route(move |a| a.show_artist(&i, &n));
        self.ui.split.set_show_content(true);
        let page = self.reset_browse("");
        // reset_browse adds a page title label: the artist header replaces it.
        if let Some(first) = self.ui.browse_box.first_child() {
            self.ui.browse_box.remove(&first);
        }
        self.ui.content_page.set_title(if name.is_empty() { "Artist" } else { name });
        let (this, id, name) = (self.clone(), id.to_string(), name.to_string());
        glib::spawn_future_local(async move {
            let res = this
                .engine
                .api(&format!("/v1/catalog/{{{{storefrontId}}}}/artists/{id}"), json!({"views": VIEWS, "limit[views]": 20}))
                .await;
            if this.page_gen.get() != page {
                return;
            }
            let v = match res {
                Ok(v) => v,
                Err(e) => return this.browse_failed(&format!("Couldn't open {name}: {e}")),
            };
            let r = &v["data"][0];
            let a = &r["attributes"];
            let name = a["name"].as_str().map(String::from).unwrap_or(name);
            this.ui.content_page.set_title(&name);
            let view = |k: &str| -> Vec<Value> {
                r.pointer(&format!("/views/{k}/data")).and_then(Value::as_array).cloned().unwrap_or_default()
            };
            let top: Vec<TrackInfo> = view("top-songs").iter().map(TrackInfo::from_resource).collect();
            this.artist_header(&id, &name, a, &top);
            if !top.is_empty() {
                this.browse_songs("Top Songs", &view("top-songs")[..top.len().min(10)]);
            }
            this.browse_cards("Latest Release", &view("latest-release"));
            this.browse_cards("Albums", &view("full-albums"));
            this.browse_cards("Singles & EPs", &view("singles"));
            this.browse_cards("Similar Artists", &view("similar-artists"));
            if let Some(notes) = a.pointer("/editorialNotes/standard").or_else(|| a.pointer("/editorialNotes/short")).and_then(Value::as_str) {
                this.browse_heading(&format!("About {name}"));
                let l = gtk::Label::builder()
                    .label(strip_tags(notes))
                    .wrap(true)
                    .xalign(0.0)
                    .max_width_chars(90)
                    .css_classes(["dim-label"])
                    .build();
                this.ui.browse_box.append(&l);
            }
        });
    }

    fn artist_header(self: &Rc<Self>, id: &str, name: &str, a: &Value, top: &[TrackInfo]) {
        let row = gtk::Box::builder().spacing(18).margin_bottom(6).build();
        let pic = gtk::Image::builder()
            .pixel_size(150)
            .overflow(gtk::Overflow::Hidden)
            .css_classes(["artist-photo"])
            .build();
        let art_url = a.pointer("/artwork/url").and_then(Value::as_str).unwrap_or("");
        art::load(&pic, &art::sized(art_url, 300));
        if art_url.is_empty() {
            pic.set_icon_name(Some("avatar-default-symbolic"));
        }
        row.append(&pic);
        let col = gtk::Box::builder().orientation(gtk::Orientation::Vertical).valign(gtk::Align::Center).spacing(6).build();
        col.append(&gtk::Label::builder().label(name).xalign(0.0).wrap(true).css_classes(["title-1"]).build());
        let genres: Vec<&str> = a["genreNames"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|g| *g != "Music").collect();
        if !genres.is_empty() {
            col.append(&gtk::Label::builder().label(genres.join(" · ")).xalign(0.0).css_classes(["dim-label"]).build());
        }
        let buttons = gtk::Box::builder().spacing(8).margin_top(6).build();
        let ids: Vec<String> = top.iter().map(|t| t.id.clone()).collect();
        for (label, shuffle, suggested) in [("Play", false, true), ("Shuffle", true, false)] {
            let b = gtk::Button::builder().label(label).css_classes(["pill"]).sensitive(!ids.is_empty()).build();
            if suggested {
                b.add_css_class("suggested-action");
            }
            let (this, ids) = (self.clone(), ids.clone());
            b.connect_clicked(move |_| {
                this.ui.shuffle_button.set_active(shuffle);
                this.set_mpris_active_playlist(None);
                this.engine.send(json!({"cmd": "setQueue", "kind": "songs", "ids": ids, "shuffle": shuffle}));
            });
            buttons.append(&b);
        }
        let st = gtk::Button::builder().label("Station").css_classes(["pill"]).tooltip_text("Start a station from this artist").build();
        let (this, id2, n2) = (self.clone(), id.to_string(), name.to_string());
        st.connect_clicked(move |_| this.start_station("artist", &id2, &n2));
        buttons.append(&st);
        col.append(&buttons);
        row.append(&col);
        self.ui.browse_box.append(&row);
    }
}

/// Editorial notes carry a little HTML (`<i>`, `<b>`, `<br>`): show them as plain text.
fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&").replace("&quot;", "\"").replace("&#39;", "'")
}

#[cfg(test)]
mod tests {
    #[test]
    fn strip_tags() {
        assert_eq!(super::strip_tags("<i>Hi</i> &amp; <b>there</b>"), "Hi & there");
    }
}
