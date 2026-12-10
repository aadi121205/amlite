//! "amlite Mix" autoplay: when the queue is about to run out, ask the recommender for more.

use std::rc::Rc;

use amlite::config::Autoplay;
use amlite::recommender::{self, RequestKind};
use gtk::glib;
use serde_json::json;

use crate::ui::App;

/// How many upcoming tracks must remain before Mix tops the queue up.
const LOW_WATER: i64 = 2;
const BATCH: usize = 8;

pub fn maybe_fill(app: &Rc<App>) {
    if app.cfg.borrow().playback.autoplay != Autoplay::Mix || app.mix_busy.get() {
        return;
    }
    let (pos, len) = (app.queue_pos.get(), app.queue_len.get());
    if len <= 0 || pos < 0 || len - 1 - pos >= LOW_WATER {
        return;
    }
    let Some(seed) = app.current.borrow().clone() else { return };
    if seed.id.is_empty() {
        return;
    }
    app.mix_busy.set(true);
    let app = app.clone();
    glib::spawn_future_local(async move {
        let picked = fill(&app, seed).await;
        app.mix_busy.set(false);
        match picked {
            Ok(0) => eprintln!("[mix] no candidates"),
            Ok(n) => eprintln!("[mix] queued {n} songs"),
            Err(e) => app.toast(&format!("Mix autoplay: {e}")),
        }
    });
}

async fn fill(app: &Rc<App>, seed: amlite::model::TrackInfo) -> Result<usize, String> {
    let sf = app.storefront.borrow().clone();
    let rng_seed = fastrand::u64(..);
    let mut cands = Vec::new();
    let mut stage2 = Vec::new();
    for req in recommender::candidate_requests(&seed, &sf) {
        let Ok(v) = app.engine.api(&req.path, req.params.clone()).await else { continue };
        match req.kind {
            RequestKind::SimilarArtists => {
                let similar = recommender::parse_similar_artists(&v);
                stage2 = recommender::top_songs_requests(&similar, &sf, 4, &app.history.borrow(), rng_seed);
            }
            RequestKind::Songs => cands.extend(req.parse(&v)),
        }
    }
    for req in stage2 {
        if let Ok(v) = app.engine.api(&req.path, req.params.clone()).await {
            cands.extend(req.parse(&v));
        }
    }
    // Don't re-add what is already queued.
    if let Ok(q) = app.engine.request(json!({"cmd": "getQueue"})).await {
        let queued: std::collections::HashSet<String> = q["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| i["id"].as_str().map(String::from))
            .collect();
        cands.retain(|c| !queued.contains(&c.id));
    }
    let picks = recommender::rank(&seed, cands, &app.history.borrow(), BATCH, rng_seed);
    if picks.is_empty() {
        return Ok(0);
    }
    let ids: Vec<&str> = picks.iter().map(|c| c.id.as_str()).collect();
    app.engine.request(json!({"cmd": "playLater", "ids": ids})).await?;
    Ok(picks.len())
}
