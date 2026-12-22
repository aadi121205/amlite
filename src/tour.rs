//! Developer aid: `AMLITE_TOUR=<dir> amlite --mock` walks through every page and saves
//! PNG screenshots, then quits. Used for headless GUI testing.

use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::glib;

use crate::ui::App;

fn shot(app: &App, dir: &std::path::Path, name: &str) {
    let w = &app.ui.window;
    let paintable = gtk::WidgetPaintable::new(Some(w));
    let snap = gtk::Snapshot::new();
    paintable.snapshot(&snap, w.width() as f64, w.height() as f64);
    let Some(node) = snap.to_node() else { return eprintln!("[tour] empty node for {name}") };
    let Some(renderer) = w.native().and_then(|n| n.renderer()) else { return };
    let tex = renderer.render_texture(&node, None);
    let path = dir.join(format!("{name}.png"));
    match tex.save_to_png(&path) {
        Ok(_) => eprintln!("[tour] saved {}", path.display()),
        Err(e) => eprintln!("[tour] {name}: {e}"),
    }
}

async fn wait(ms: u64) {
    glib::timeout_future(Duration::from_millis(ms)).await;
}

pub fn run(app: Rc<App>, dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    glib::spawn_future_local(async move {
        wait(2500).await;
        shot(&app, &dir, "01-start");
        app.navigate("foryou");
        wait(2500).await;
        shot(&app, &dir, "02-foryou");
        app.navigate("explore");
        wait(2500).await;
        shot(&app, &dir, "02b-explore");
        app.navigate("curated");
        wait(3000).await;
        shot(&app, &dir, "02c-curated");
        app.navigate("search");
        app.ui_search("midnight");
        wait(2500).await;
        shot(&app, &dir, "03-search");
        app.navigate("albums");
        wait(2500).await;
        shot(&app, &dir, "04-albums");
        app.navigate("playlists");
        wait(2000).await;
        shot(&app, &dir, "05-playlists");
        app.navigate("songs");
        wait(2000).await;
        app.play_list_ctx(0, false);
        wait(4000).await;
        shot(&app, &dir, "06-songs-playing");
        app.navigate("queue");
        wait(1500).await;
        shot(&app, &dir, "07-queue");
        app.engine.send(serde_json::json!({"cmd": "seek", "position": 30.0}));
        app.navigate("lyrics");
        wait(2000).await;
        shot(&app, &dir, "08-lyrics");
        app.navigate("settings");
        wait(800).await;
        shot(&app, &dir, "09-settings");
        // Mix autoplay: a one-song queue should get topped up by the recommender.
        let first = app.current.borrow().as_ref().map(|t| t.id.clone()).unwrap_or_default();
        app.engine.send(serde_json::json!({"cmd": "setQueue", "kind": "songs", "ids": [first]}));
        wait(3000).await;
        eprintln!("[tour] mix: queue length after single-song queue = {}", app.queue_len.get());
        app.navigate("queue");
        wait(1500).await;
        shot(&app, &dir, "10-mix-queue");
        // Resizing: both panels wanted, from a wide window down to the smallest and back.
        app.navigate("albums");
        app.play_list_ctx(0, false);
        app.navigate("songs");
        wait(2000).await;
        app.play_list_ctx(0, false);
        for (w, h) in [(1500, 860), (1100, 740), (900, 640), (680, 600), (420, 800), (380, 400), (1500, 860)] {
            app.ui.window.set_default_size(w, h);
            app.navigate("queue");
            app.navigate("lyrics");
            wait(1500).await;
            // the small player takes over again after the panel requests above
            let _ = gtk::prelude::WidgetExt::activate_action(&app.ui.window, "win.player", None);
            wait(1500).await;
            shot(&app, &dir, &format!("11-size-{w}x{h}"));
        }
        let _ = gtk::prelude::WidgetExt::activate_action(&app.ui.window, "win.library", None);
        app.ui.window.set_default_size(420, 700);
        wait(800).await;
        app.navigate("albums");
        wait(2000).await;
        shot(&app, &dir, "12-small-library");
        app.navigate("search");
        app.ui_search("midnight");
        wait(2000).await;
        shot(&app, &dir, "13-small-search");
        app.navigate("settings");
        wait(800).await;
        shot(&app, &dir, "14-small-settings");
        app.ui.window.set_default_size(1500, 860);
        wait(2000).await;
        shot(&app, &dir, "15-grown-back");
        if let Some(a) = app.ui.window.application() {
            a.quit();
        }
    });
}

/// Sign-in flow with the mock engine started as `--no-token`:
/// sign-in page → fetch token → engine restart → Apple sign-in → signed in.
pub fn run_signin(app: Rc<App>, dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    glib::spawn_future_local(async move {
        wait(2500).await;
        shot(&app, &dir, "s1-signin-page");
        app.authorize();
        wait(150).await;
        shot(&app, &dir, "s2-connecting");
        wait(3500).await;
        eprintln!("[tour] after sign-in: page = {:?}", app.ui_page());
        shot(&app, &dir, "s3-signed-in");
        if let Some(a) = app.ui.window.application() {
            a.quit();
        }
    });
}

// ───────────────────────────── click tour ─────────────────────────────
//
// `AMLITE_TOUR=<dir> AMLITE_TOUR_CLICKS=1 amlite --mock` (mock) or `AMLITE_TOUR_REAL=1` (real
// account, engine in dry-run: playback/queue/sign-in commands are recorded, never sent).
// Clicks are real pointer events injected through mutter's RemoteDesktop D-Bus API (headless
// mutter in scripts/headless-tour.sh), so they go through GTK's normal event handling exactly
// like a user's click — gestures, FlowBox/ListBox activation, buttons nested in rows.

use std::cell::{Cell, RefCell};

use gtk::gio;

fn walk(w: &gtk::Widget, out: &mut Vec<gtk::Widget>) {
    out.push(w.clone());
    let mut c = w.first_child();
    while let Some(ch) = c {
        walk(&ch, out);
        c = ch.next_sibling();
    }
}

fn all(root: &impl IsA<gtk::Widget>) -> Vec<gtk::Widget> {
    let mut v = Vec::new();
    walk(root.upcast_ref(), &mut v);
    v
}

fn by_id(app: &App, id: &str) -> gtk::Widget {
    all(&app.ui.window)
        .into_iter()
        .find(|w| w.buildable_id().as_deref() == Some(id))
        .unwrap_or_else(|| panic!("[tour] no widget {id}"))
}

fn children(w: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut v = Vec::new();
    let mut c = w.first_child();
    while let Some(ch) = c {
        c = ch.next_sibling();
        v.push(ch);
    }
    v
}

fn label_text(app: &App, id: &str) -> String {
    by_id(app, id).downcast::<gtk::Label>().map(|l| l.label().to_string()).unwrap_or_default()
}

fn header_title(app: &App) -> String {
    by_id(app, "content_page").downcast::<adw::NavigationPage>().map(|p| adw::prelude::NavigationPageExt::title(&p).to_string()).unwrap_or_default()
}

/// Virtual pointer through org.gnome.Mutter.RemoteDesktop (relative motion, calibrated against
/// the motion events the window actually receives).
struct Pointer {
    conn: gio::DBusConnection,
    session: String,
    at: Rc<Cell<Option<(f64, f64)>>>,
    win: adw::ApplicationWindow,
}

impl Pointer {
    async fn new(app: &App) -> Result<Pointer, String> {
        let conn = gio::bus_get_future(gio::BusType::Session).await.map_err(|e| e.to_string())?;
        let r = conn
            .call_future(
                Some("org.gnome.Mutter.RemoteDesktop"),
                "/org/gnome/Mutter/RemoteDesktop",
                "org.gnome.Mutter.RemoteDesktop",
                "CreateSession",
                None,
                Some(glib::VariantTy::new("(o)").unwrap()),
                gio::DBusCallFlags::NONE,
                5000,
            )
            .await
            .map_err(|e| e.to_string())?;
        let session = r.child_value(0).str().unwrap_or_default().to_string();
        let at = Rc::new(Cell::new(None));
        let motion = gtk::EventControllerMotion::new();
        motion.set_propagation_phase(gtk::PropagationPhase::Capture);
        let a = at.clone();
        motion.connect_motion(move |_, x, y| a.set(Some((x, y))));
        let a = at.clone();
        motion.connect_enter(move |_, x, y| a.set(Some((x, y))));
        app.ui.window.add_controller(motion);
        let p = Pointer { conn, session, at, win: app.ui.window.clone() };
        p.call("Start", None).await?;
        Ok(p)
    }

    async fn call(&self, method: &str, args: Option<glib::Variant>) -> Result<(), String> {
        self.conn
            .call_future(
                Some("org.gnome.Mutter.RemoteDesktop"),
                &self.session,
                "org.gnome.Mutter.RemoteDesktop.Session",
                method,
                args.as_ref(),
                None,
                gio::DBusCallFlags::NONE,
                5000,
            )
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    async fn rel(&self, dx: f64, dy: f64) {
        if let Err(e) = self.call("NotifyPointerMotionRelative", Some((dx, dy).to_variant())).await {
            eprintln!("[tour] pointer motion failed: {e}");
        }
        wait(40).await;
    }

    /// Move the pointer to window coordinates (x, y).
    async fn move_to(&self, x: f64, y: f64) -> bool {
        if self.at.get().is_none() {
            self.rel(-10000.0, -10000.0).await;
            self.rel(300.0, 300.0).await;
        }
        for _ in 0..6 {
            let Some((cx, cy)) = self.at.get() else {
                self.rel(100.0, 100.0).await;
                continue;
            };
            let (dx, dy) = (x - cx, y - cy);
            if dx.abs() < 1.5 && dy.abs() < 1.5 {
                return true;
            }
            self.rel(dx, dy).await;
        }
        eprintln!("[tour] pointer couldn't reach ({x:.0},{y:.0}), at {:?}", self.at.get());
        false
    }

    /// Hover the centre of `w` (scrolling it into view first).
    async fn hover(&self, w: &impl IsA<gtk::Widget>) -> bool {
        self.hover_with(w, true).await
    }

    async fn hover_with(&self, w: &impl IsA<gtk::Widget>, focus: bool) -> bool {
        let w = w.upcast_ref::<gtk::Widget>();
        let mut f = Some(w.clone()).filter(|_| focus);
        // Focus it (or its nearest focusable ancestor): scrolls it into view in a ScrolledWindow.
        while let Some(x) = f {
            if x.is_focusable() && x.can_focus() {
                x.grab_focus();
                wait(150).await;
                break;
            }
            f = x.parent();
        }
        // Scroll the nearest ScrolledWindow so the widget is fully inside it.
        if let Some(sw) = w.ancestor(gtk::ScrolledWindow::static_type()).and_downcast::<gtk::ScrolledWindow>()
            && let Some(b) = w.compute_bounds(&sw)
        {
            let adj = sw.vadjustment();
            let (top, bottom, h) = (b.y() as f64, (b.y() + b.height()) as f64, sw.height() as f64);
            if top < 0.0 || bottom > h {
                adj.set_value((adj.value() + top - (h - b.height() as f64).max(0.0) / 2.0).clamp(0.0, adj.upper()));
                wait(250).await;
            }
        }
        let Some(b) = w.compute_bounds(&self.win) else {
            eprintln!("[tour] {} isn't on screen", w.type_().name());
            return false;
        };
        let (x, y) = ((b.x() + b.width() / 2.0) as f64, (b.y() + b.height() / 2.0) as f64);
        // Never click blindly: the widget under that point must be the target (or inside it).
        let hit = self.win.pick(x, y, gtk::PickFlags::DEFAULT);
        if !hit.as_ref().is_some_and(|h| h == w || h.is_ancestor(w)) {
            eprintln!("[tour] {} at ({x:.0},{y:.0}) is covered by {:?}", w.type_().name(), hit.map(|h| h.type_().name()));
            return false;
        }
        self.move_to(x, y).await
    }

    /// Real left click (press + release) on the centre of `w`.
    async fn click(&self, w: &impl IsA<gtk::Widget>) -> bool {
        if !self.hover(w).await {
            return false;
        }
        for down in [true, false] {
            if let Err(e) = self.call("NotifyPointerButton", Some((272i32, down).to_variant())).await {
                eprintln!("[tour] pointer button failed: {e}");
                return false;
            }
            wait(40).await;
        }
        wait(60).await;
        true
    }
}

struct Checks {
    results: RefCell<Vec<(bool, String)>>,
}

impl Checks {
    fn check(&self, ok: bool, what: impl Into<String>) {
        let what = what.into();
        eprintln!("[tour] {} {what}", if ok { "PASS" } else { "FAIL" });
        self.results.borrow_mut().push((ok, what));
    }
}

/// Wait up to `ms` for `cond`.
async fn until(ms: u64, cond: impl Fn() -> bool) -> bool {
    let mut t = 0;
    while !cond() {
        if t >= ms {
            return false;
        }
        wait(100).await;
        t += 100;
    }
    true
}

/// The last command the UI sent, ignoring the Mix autoplay's `playLater` top-ups (a short
/// queue, e.g. a single, gets them right after it starts).
fn last_sent(app: &App) -> Option<serde_json::Value> {
    app.engine.sent.borrow().iter().rev().find(|v| v["cmd"] != "playLater").cloned()
}

fn cards(flow: &gtk::Widget) -> Vec<gtk::Widget> {
    all(flow).into_iter().filter(|w| w.has_css_class("album-card")).collect()
}

fn sub(w: &gtk::Widget, class: &str) -> Option<gtk::Widget> {
    all(w).into_iter().find(|c| c.has_css_class(class))
}

fn rows(lb: &gtk::Widget) -> Vec<gtk::Widget> {
    children(lb).into_iter().filter(|w| w.is::<gtk::ListBoxRow>()).collect()
}

pub fn run_clicks(app: Rc<App>, dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    let real = app.engine.dry_run.get();
    glib::spawn_future_local(async move {
        let c = Checks { results: RefCell::new(Vec::new()) };
        app.ui.window.maximize();
        let started = until(if real { 90_000 } else { 15_000 }, || {
            app.ui_page().is_some_and(|p| p != "status")
        })
        .await;
        c.check(started, format!("engine ready, signed in (page {:?})", app.ui_page()));
        wait(2500).await;
        shot(&app, &dir, "c00-start");
        let p = match Pointer::new(&app).await {
            Ok(p) => p,
            Err(e) => {
                eprintln!("[tour] FAIL no virtual pointer: {e}");
                if let Some(a) = app.ui.window.application() {
                    a.quit();
                }
                return;
            }
        };
        let sidebar = by_id(&app, "sidebar_list");
        let side_row = |name: &str| {
            rows(&sidebar).into_iter().find(|r| r.widget_name() == name).expect("sidebar row")
        };
        let grid = by_id(&app, "grid_flow");
        let list = by_id(&app, "list_tracks");
        let back = by_id(&app, "back_button");

        // ── every sidebar row ──
        for (name, page, title) in [
            ("foryou", "browse", "For You"),
            ("radio", "browse", "Radio"),
            ("recent", "list", "Recently Played"),
            ("recently-added", "grid", "Recently Added"),
            ("songs", "list", "Songs"),
            ("albums", "grid", "Albums"),
            ("playlists", "grid", "Playlists"),
            ("explore", "browse", "Explore"),
            ("curated", "browse", "Apple Music Playlists"),
            ("search", "search", "Search"),
        ] {
            p.click(&side_row(name)).await;
            let ok = until(3000, || app.ui_page().as_deref() == Some(page) && header_title(&app) == title).await;
            c.check(ok, format!("sidebar click {name} → page {:?}, title {:?}", app.ui_page(), header_title(&app)));
        }

        // ── re-clicking the selected row, and clicking after navigate() selected a row ──
        app.navigate("albums"); // programmatic: selects the Albums row
        until(20_000, || !cards(&grid).is_empty()).await;
        p.click(&sub(&cards(&grid)[0], "card-title").unwrap()).await;
        until(15_000, || app.ui_page().as_deref() == Some("list")).await;
        p.click(&side_row("albums")).await; // already selected
        let ok = until(3000, || app.ui_page().as_deref() == Some("grid") && header_title(&app) == "Albums").await;
        c.check(ok, format!("sidebar: click on already-selected Albums from an album page → {:?} {:?}", app.ui_page(), header_title(&app)));
        p.click(&side_row("albums")).await; // and once more
        let ok = until(3000, || app.ui_page().as_deref() == Some("grid") && !back.is_visible()).await;
        c.check(ok, "sidebar: second click on the selected row keeps working");
        app.navigate("songs");
        p.click(&side_row("playlists")).await;
        let ok = until(3000, || header_title(&app) == "Playlists").await;
        c.check(ok, format!("sidebar: click after programmatic navigate(songs) → {:?}", header_title(&app)));

        // ── grid pages: cards open, hover reveals play, play button plays ──
        for (name, shot_name) in [("albums", "c01-albums"), ("playlists", "c03-playlists"), ("recently-added", "c05-recently-added")] {
            p.click(&side_row(name)).await;
            let loaded = until(20_000, || !cards(&grid).is_empty()).await;
            let cs = cards(&grid);
            let types: std::collections::BTreeSet<String> = cs.iter().map(|w| w.widget_name().to_string()).collect();
            c.check(loaded, format!("{name}: {} cards, types {types:?}", cs.len()));
            if !loaded {
                shot(&app, &dir, shot_name);
                continue;
            }
            wait(1500).await; // artwork
            // Recently Added: open one card of every resource type it returned.
            let picks: Vec<gtk::Widget> = if name == "recently-added" {
                types.iter().filter_map(|t| cs.iter().find(|w| w.widget_name() == t.as_str()).cloned()).collect()
            } else {
                vec![cs[0].clone()]
            };
            // Pure hover (focus elsewhere, so only :hover can reveal the play button).
            side_row(name).grab_focus();
            p.hover_with(&cs[0], false).await;
            wait(400).await;
            c.check(
                cs[0].state_flags().contains(gtk::StateFlags::PRELIGHT),
                format!("{name}: pointer hovers first card (play button revealed by :hover)"),
            );
            shot(&app, &dir, &format!("{shot_name}-hover"));
            for (i, card) in picks.iter().enumerate() {
                let ty = card.widget_name().to_string();
                if i > 0 {
                    p.click(&side_row(name)).await;
                    until(20_000, || !cards(&grid).is_empty()).await;
                    wait(300).await;
                }
                let card = if i > 0 {
                    match cards(&grid).into_iter().find(|w| w.widget_name() == ty.as_str()) {
                        Some(w) => w,
                        None => continue,
                    }
                } else {
                    card.clone()
                };
                // play button (hover first so it is visible, like a user would)
                let n_sent = app.engine.sent.borrow().len();
                if let Some(play) = sub(&card, "card-play") {
                    p.hover(&card).await;
                    p.click(&play).await;
                    let sent = until(2000, || app.engine.sent.borrow().len() > n_sent).await;
                    let cmd = last_sent(&app);
                    let page_kept = app.ui_page().as_deref() == Some("grid");
                    c.check(
                        sent && page_kept && cmd.as_ref().is_some_and(|v| v["cmd"] == "setQueue"),
                        format!("{name}/{ty}: play button → {} (page stays {:?})",
                            cmd.map(|v| v.to_string()).unwrap_or_default(), app.ui_page()),
                    );
                }
                // card body opens it
                let title = sub(&card, "card-title").expect("card title");
                p.click(&title).await;
                let opened = until(15_000, || app.ui_page().as_deref() == Some("list") && !rows(&list).is_empty()).await;
                c.check(
                    opened,
                    format!("{name}/{ty}: card click → page {:?} {:?}, {} tracks, subtitle {:?}",
                        app.ui_page(), label_text(&app, "list_title"), rows(&list).len(), label_text(&app, "list_subtitle")),
                );
                wait(1200).await;
                shot(&app, &dir, &format!("{shot_name}-open-{ty}"));
                if opened {
                    // track row click plays from that row
                    let rs = rows(&list);
                    let idx = 1.min(rs.len() - 1);
                    let n_sent = app.engine.sent.borrow().len();
                    p.click(&rs[idx]).await;
                    until(2000, || app.engine.sent.borrow().len() > n_sent).await;
                    let cmd = last_sent(&app).filter(|_| app.engine.sent.borrow().len() > n_sent);
                    c.check(
                        cmd.as_ref().is_some_and(|v| v["cmd"] == "setQueue" && v["startIndex"] == idx),
                        format!("{name}/{ty}: track row {idx} click → {}", cmd.map(|v| v.to_string()).unwrap_or_default()),
                    );
                }
                // back button returns to the grid with its title
                let vis = back.is_visible();
                p.click(&back).await;
                let ok = until(2000, || app.ui_page().as_deref() == Some("grid")).await;
                c.check(vis && ok, format!("{name}: back → page {:?}, title {:?}", app.ui_page(), header_title(&app)));
            }
            shot(&app, &dir, shot_name);
            // Load more
            let more = by_id(&app, "grid_more");
            if more.is_visible() {
                let before = cards(&grid).len();
                p.click(&more).await;
                let ok = until(15_000, || cards(&grid).len() > before).await;
                c.check(ok, format!("{name}: load more {before} → {}", cards(&grid).len()));
            }
        }

        // ── track row menu: Play next ──
        p.click(&side_row("songs")).await;
        until(20_000, || !rows(&list).is_empty()).await;
        wait(800).await;
        if let Some(row) = rows(&list).first() {
            let mb = all(row).into_iter().find(|w| w.is::<gtk::MenuButton>()).expect("menu button");
            p.click(&mb).await;
            wait(400).await;
            shot(&app, &dir, "c06-row-menu");
            let pop = all(&mb).into_iter().find(|w| w.is::<gtk::Popover>());
            let pn = pop.as_ref().and_then(|po| {
                all(po).into_iter().find(|w| w.downcast_ref::<gtk::Button>().is_some_and(|b| b.label().as_deref() == Some("Play Next")))
            });
            c.check(pop.as_ref().is_some_and(|w| w.is_visible()), "songs: row menu opens");
            let popover = pop.clone().and_then(|w| w.downcast::<gtk::Popover>().ok());
            let n_sent = app.engine.sent.borrow().len();
            if let Some(pn) = pn.and_then(|w| w.downcast::<gtk::Button>().ok()) {
                // The popover is its own surface (the virtual pointer is calibrated against the
                // main window), so its button is activated directly.
                pn.emit_clicked();
                until(2000, || app.engine.sent.borrow().len() > n_sent).await;
                let cmd = last_sent(&app).filter(|_| app.engine.sent.borrow().len() > n_sent);
                c.check(cmd.as_ref().is_some_and(|v| v["cmd"] == "playNext"),
                    format!("songs: Play next → {}", cmd.map(|v| v.to_string()).unwrap_or_default()));
            }
            if let Some(po) = popover {
                c.check(!po.is_visible(), "songs: row menu closes after Play next");
                po.popdown();
                wait(200).await;
            }
            let more = by_id(&app, "list_more");
            if more.is_visible() {
                let before = rows(&list).len();
                p.click(&more).await;
                let ok = until(15_000, || rows(&list).len() > before).await;
                c.check(ok, format!("songs: load more {before} → {}", rows(&list).len()));
            }
        }

        // ── For You ──
        let browse = by_id(&app, "browse_box");
        p.click(&side_row("foryou")).await;
        let loaded = until(20_000, || !cards(&browse).is_empty()).await;
        let cs = cards(&browse);
        let types: std::collections::BTreeSet<String> = cs.iter().map(|w| w.widget_name().to_string()).collect();
        c.check(loaded, format!("for you: {} cards, types {types:?}", cs.len()));
        wait(1500).await;
        shot(&app, &dir, "c07-foryou");
        for ty in types.iter().filter(|t| !matches!(t.as_str(), "stations" | "artists")) {
            if app.ui_page().as_deref() != Some("browse") {
                p.click(&side_row("foryou")).await;
                until(20_000, || !cards(&browse).is_empty()).await;
                wait(300).await;
            }
            let Some(card) = cards(&browse).into_iter().find(|w| w.widget_name() == ty.as_str()) else { continue };
            p.click(&sub(&card, "card-title").unwrap()).await;
            let opened = until(15_000, || app.ui_page().as_deref() == Some("list") && !rows(&list).is_empty()).await;
            let opened = opened && header_title(&app) != "For You";
            c.check(opened, format!("for you/{ty}: card click → {:?} {:?}, {} tracks",
                app.ui_page(), label_text(&app, "list_title"), rows(&list).len()));
            p.click(&back).await;
            until(2000, || app.ui_page().as_deref() == Some("browse")).await;
        }
        if let Some(card) = cards(&browse).into_iter().find(|w| w.widget_name() == "stations") {
            let n_sent = app.engine.sent.borrow().len();
            p.click(&sub(&card, "card-title").unwrap()).await;
            until(2000, || app.engine.sent.borrow().len() > n_sent).await;
            let cmd = last_sent(&app).filter(|_| app.engine.sent.borrow().len() > n_sent);
            c.check(cmd.as_ref().is_some_and(|v| v["kind"] == "station"),
                format!("for you/station: click → {}", cmd.map(|v| v.to_string()).unwrap_or_default()));
        }

        // ── Search: song row, album card, artist card ──
        p.click(&side_row("search")).await;
        app.ui_search(if real { "radiohead" } else { "static" });
        let results = by_id(&app, "search_results");
        let ok = until(15_000, || all(&results).iter().any(|w| w.has_css_class("album-card"))).await;
        c.check(ok, "search: results shown");
        wait(1500).await;
        shot(&app, &dir, "c08-search");
        if let Some(row) = all(&results).into_iter().find(|w| w.is::<adw::ActionRow>()) {
            let n_sent = app.engine.sent.borrow().len();
            p.click(&row).await;
            until(2000, || app.engine.sent.borrow().len() > n_sent).await;
            let cmd = last_sent(&app).filter(|_| app.engine.sent.borrow().len() > n_sent);
            c.check(cmd.as_ref().is_some_and(|v| v["cmd"] == "setQueue" && v["kind"] == "songs"),
                format!("search: song row → {}", cmd.map(|v| v.to_string()).unwrap_or_default()));
        }
        for ty in ["albums", "artists", "playlists"] {
            if app.ui_page().as_deref() != Some("search") {
                p.click(&back).await;
                until(2000, || app.ui_page().as_deref() == Some("search")).await;
            }
            let Some(card) = all(&results).into_iter().find(|w| w.has_css_class("album-card") && w.widget_name() == ty) else { continue };
            p.click(&sub(&card, "card-title").unwrap()).await;
            let opened = if ty == "artists" {
                // artist page: header with the artist, top songs, albums…
                let browse = by_id(&app, "browse_box");
                until(15_000, || app.ui_page().as_deref() == Some("browse") && !cards(&browse).is_empty()).await
            } else {
                until(15_000, || app.ui_page().as_deref() == Some("list") && !rows(&list).is_empty()).await
            };
            if ty == "artists" {
                wait(1200).await;
                shot(&app, &dir, "c09b-artist");
            }
            c.check(opened, format!("search/{ty}: card click → {:?} {:?}, {} tracks",
                app.ui_page(), label_text(&app, "list_title"), rows(&list).len()));
            wait(800).await;
            shot(&app, &dir, &format!("c09-search-{ty}"));
            p.click(&back).await;
            let ok = until(2000, || app.ui_page().as_deref() == Some("search")).await;
            c.check(ok, format!("search/{ty}: back → {:?}", app.ui_page()));
        }

        // ── Queue + lyrics (mock only: real data must not start playback) ──
        if !real {
            p.click(&side_row("albums")).await;
            until(20_000, || !cards(&grid).is_empty()).await;
            let card = cards(&grid)[0].clone();
            p.click(&sub(&card, "card-title").unwrap()).await;
            until(15_000, || rows(&list).len() > 2).await;
            p.click(&by_id(&app, "list_play")).await;
            until(5000, || app.queue_len.get() > 2).await;
            // now playing → the album page of the playing song
            let album = app.current.borrow().as_ref().map(|t| t.album.clone()).unwrap_or_default();
            p.click(&by_id(&app, "now_button")).await;
            let ok = until(15_000, || app.ui_page().as_deref() == Some("list") && label_text(&app, "list_title") == album).await;
            c.check(ok, format!("now playing click → album {album:?}, page {:?} title {:?}", app.ui_page(), label_text(&app, "list_title")));
            p.click(&by_id(&app, "queue_toggle")).await;
            let ql = by_id(&app, "queue_list");
            until(3000, || rows(&ql).len() > 2).await;
            wait(300).await;
            let qr = rows(&ql);
            if qr.len() > 2 {
                p.click(&qr[2]).await;
                let ok = until(3000, || app.queue_pos.get() == 2).await;
                c.check(ok, format!("queue: row 2 click → position {}", app.queue_pos.get()));
            }
            shot(&app, &dir, "c10-queue");
            p.click(&by_id(&app, "queue_toggle")).await; // close the queue panel
            p.click(&by_id(&app, "lyrics_toggle")).await;
            let lb = by_id(&app, "lyrics_box");
            let ok = until(5000, || children(&lb).len() > 5).await;
            if ok {
                wait(500).await;
                let target = children(&lb)[4].clone();
                let n_sent = app.engine.sent.borrow().len();
                p.click(&target).await;
                until(2000, || app.engine.sent.borrow().len() > n_sent).await;
                let cmd = last_sent(&app).filter(|_| app.engine.sent.borrow().len() > n_sent);
                c.check(cmd.as_ref().is_some_and(|v| v["cmd"] == "seek"),
                    format!("lyrics: line click → {}", cmd.map(|v| v.to_string()).unwrap_or_default()));
                shot(&app, &dir, "c11-lyrics");
            } else {
                c.check(false, "lyrics: no lines to click");
            }
            app.engine.send(serde_json::json!({"cmd": "pause"}));
        }

        let res = c.results.take();
        let fails = res.iter().filter(|(ok, _)| !ok).count();
        eprintln!("[tour] click tour done: {} checks, {fails} failed", res.len());
        for (_, what) in res.iter().filter(|(ok, _)| !ok) {
            eprintln!("[tour]   failed: {what}");
        }
        let _ = p.call("Stop", None).await;
        if let Some(a) = app.ui.window.application() {
            a.quit();
        }
    });
}
