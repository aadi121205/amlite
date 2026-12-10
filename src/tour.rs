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
