//! Search page: recent searches (when the box is empty), live suggestions, a "Top Results"
//! row, then songs, artists, albums and playlists.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use serde_json::{json, Value};

use amlite::model::TrackInfo;

use super::{clear_box, App};

impl App {
    /// Remember a search term (when the user commits to it).
    pub(super) fn remember_search(&self, q: &str) {
        let mut h = self.search_history.borrow_mut();
        if h.add(q) && !self.mock {
            let _ = h.save();
        }
    }

    /// Empty search box: recent searches, each with a remove button, and "Clear".
    pub(super) fn show_search_history(self: &Rc<Self>) {
        self.search_gen.set(self.search_gen.get() + 1); // drop late results
        let out = &self.ui.search_results;
        clear_box(out);
        let terms = self.search_history.borrow().terms.clone();
        if terms.is_empty() {
            let l = gtk::Label::builder()
                .label("Search Apple Music for songs, albums, artists and playlists")
                .margin_top(24)
                .css_classes(["dim-label"])
                .build();
            out.append(&l);
            return;
        }
        let head = gtk::Box::builder().spacing(6).build();
        head.append(&gtk::Label::builder().label("Recent Searches").xalign(0.0).hexpand(true).css_classes(["title-3"]).build());
        let clear = gtk::Button::builder().label("Clear").css_classes(["flat"]).build();
        let t = self.clone();
        clear.connect_clicked(move |_| {
            {
                let mut h = t.search_history.borrow_mut();
                h.clear();
                if !t.mock {
                    let _ = h.save();
                }
            }
            t.show_search_history();
        });
        head.append(&clear);
        out.append(&head);
        let lb = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
        for term in terms {
            let row = adw::ActionRow::builder().title(glib::markup_escape_text(&term)).activatable(true).build();
            row.add_prefix(&gtk::Image::from_icon_name("document-open-recent-symbolic"));
            let rm = gtk::Button::builder()
                .icon_name("window-close-symbolic")
                .tooltip_text("Remove from history")
                .valign(gtk::Align::Center)
                .css_classes(["flat", "circular"])
                .build();
            let (t, tm) = (self.clone(), term.clone());
            rm.connect_clicked(move |_| {
                {
                    let mut h = t.search_history.borrow_mut();
                    h.remove(&tm);
                    if !t.mock {
                        let _ = h.save();
                    }
                }
                t.show_search_history();
            });
            row.add_suffix(&rm);
            let (t, tm) = (self.clone(), term.clone());
            row.connect_activated(move |_| t.ui.search_entry.set_text(&tm));
            lb.append(&row);
        }
        out.append(&lb);
    }

    pub fn search(self: &Rc<Self>, q: String) {
        let generation = self.search_gen.get() + 1;
        self.search_gen.set(generation);
        let this = self.clone();
        glib::spawn_future_local(async move {
            // Suggestions and results in parallel.
            let (e1, q1) = (this.engine.clone(), q.clone());
            let sugg_fut = async move {
                e1.api("/v1/catalog/{{storefrontId}}/search/suggestions", json!({"term": q1, "kinds": "terms", "limit": 8})).await
            };
            let (e2, q2) = (this.engine.clone(), q.clone());
            let res_fut = async move {
                e2.api(
                    "/v1/catalog/{{storefrontId}}/search",
                    json!({"term": q2, "types": "songs,albums,artists,playlists", "limit": 12, "with": "topResults"}),
                )
                .await
            };
            let (sugg, res) = futures_join(sugg_fut, res_fut).await;
            if this.search_gen.get() != generation {
                return; // a newer search superseded this one
            }
            let v = match res {
                Ok(v) => v,
                Err(e) => return this.toast(&format!("Search failed: {e}")),
            };
            let out = &this.ui.search_results;
            clear_box(out);
            let section = |title: &str| {
                let l = gtk::Label::builder().label(title).xalign(0.0).css_classes(["title-3"]).build();
                out.append(&l);
            };

            // Suggested terms as chips (skip the one already typed).
            let terms: Vec<(String, String)> = sugg
                .ok()
                .and_then(|s| s.pointer("/results/suggestions").and_then(Value::as_array).cloned())
                .unwrap_or_default()
                .iter()
                .filter(|s| s["kind"].as_str() == Some("terms"))
                .filter_map(|s| {
                    let term = s["searchTerm"].as_str()?.to_string();
                    let shown = s["displayTerm"].as_str().unwrap_or(&term).to_string();
                    Some((term, shown))
                })
                .filter(|(t, _)| !t.eq_ignore_ascii_case(q.trim()))
                .collect();
            if !terms.is_empty() {
                let flow = gtk::FlowBox::builder()
                    .selection_mode(gtk::SelectionMode::None)
                    .min_children_per_line(2)
                    .max_children_per_line(8)
                    .column_spacing(6)
                    .row_spacing(6)
                    .build();
                for (term, shown) in terms {
                    let b = gtk::Button::builder().label(&shown).css_classes(["pill", "genre-chip"]).build();
                    let t = this.clone();
                    b.connect_clicked(move |_| {
                        t.remember_search(&term);
                        t.ui.search_entry.set_text(&term);
                    });
                    flow.append(&gtk::FlowBoxChild::builder().child(&b).focusable(false).css_classes(["card-child"]).build());
                }
                out.append(&flow);
            }

            // Top results: the best matches of any kind, as cards (songs play when clicked).
            if let Some(top) = v.pointer("/results/top/data").and_then(Value::as_array).filter(|a| !a.is_empty()) {
                section("Top Results");
                let row = this.card_row(top);
                out.append(&row);
            }

            let songs: Vec<TrackInfo> = v
                .pointer("/results/songs/data")
                .and_then(Value::as_array)
                .map(|a| a.iter().map(TrackInfo::from_resource).collect())
                .unwrap_or_default();
            if !songs.is_empty() {
                section("Songs");
                let lb = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).css_classes(["boxed-list"]).build();
                let ids: Vec<String> = songs.iter().map(|s| s.id.clone()).collect();
                for (i, s) in songs.iter().enumerate() {
                    let (t, ids) = (this.clone(), ids.clone());
                    lb.append(&this.track_row(s, move || {
                        t.remember_search(&t.ui.search_entry.text());
                        t.set_mpris_active_playlist(None);
                        t.engine.send(json!({"cmd": "setQueue", "kind": "songs", "ids": ids, "startIndex": i}))
                    }));
                }
                out.append(&lb);
            }
            for (key, title) in [("artists", "Artists"), ("albums", "Albums"), ("playlists", "Playlists")] {
                let items = v.pointer(&format!("/results/{key}/data")).and_then(Value::as_array);
                let Some(items) = items.filter(|a| !a.is_empty()) else { continue };
                section(title);
                let flow = gtk::FlowBox::builder()
                    .selection_mode(gtk::SelectionMode::None)
                    .homogeneous(true)
                    .min_children_per_line(2)
                    .max_children_per_line(8)
                    .column_spacing(12)
                    .row_spacing(12)
                    .build();
                for r in items {
                    flow.append(&this.card(r, if key == "artists" { Some("Artist") } else { None }));
                }
                out.append(&flow);
            }
            if out.first_child().is_none() {
                let l = gtk::Label::builder().label("No results").css_classes(["dim-label"]).build();
                out.append(&l);
            }
        });
    }

    /// One horizontally scrolling row of cards (songs included: a song card plays the song).
    pub(super) fn card_row(self: &Rc<Self>, items: &[Value]) -> gtk::ScrolledWindow {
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
            let caption = match r["type"].as_str() {
                Some("artists") => Some("Artist".to_string()),
                Some("songs") => Some(format!("Song · {}", r.pointer("/attributes/artistName").and_then(Value::as_str).unwrap_or(""))),
                _ => None,
            };
            flow.append(&self.card(r, caption.as_deref()));
        }
        gtk::ScrolledWindow::builder()
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .child(&flow)
            .build()
    }
}

/// Await two futures concurrently on the GLib main loop (both are engine requests).
async fn futures_join<A: 'static, B: 'static>(
    a: impl std::future::Future<Output = A> + 'static,
    b: impl std::future::Future<Output = B> + 'static,
) -> (A, B) {
    let a = glib::spawn_future_local(a);
    let b = glib::spawn_future_local(b);
    (a.await.expect("join"), b.await.expect("join"))
}
