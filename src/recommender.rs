//! "Mix" — amlite's own autoplay algorithm.
//!
//! When the queue runs dry, Mix picks what to play next, seeded by the track that
//! just played. It is a small, transparent, deterministic-given-a-seed pipeline:
//!
//! ## 1. Gather candidates (two API stages)
//!
//! *Stage 1* ([`candidate_requests`]):
//! - similar artists of the seed artist (`/artists/{id}/view/similar-artists`) — these
//!   are **not** songs; they feed stage 2;
//! - the seed artist's top songs;
//! - personal signals: `/v1/me/recommendations`, `/v1/me/history/heavy-rotation`,
//!   `/v1/me/recent/played/tracks`.
//!
//! *Stage 2* ([`top_songs_requests`]): top songs of a handful of similar artists,
//! chosen by weighted sampling that favours the closest ones but still rotates
//! through the long tail so consecutive mixes differ.
//!
//! Each request carries a [`Source`], which becomes the candidate's *proximity* to
//! the seed (closest similar artist ≈ 1.0, personal recommendations ≈ 0.35, …).
//! [`parse_candidates`] walks any Apple Music API response recursively, so songs are
//! found whether they are top-level `data`, inside `views`, `results`, or nested in
//! playlist/album `relationships.tracks`.
//!
//! ## 2. Filter and dedupe
//!
//! Hard exclusions: the seed itself, and anything played/skipped in the last
//! [`Tuning::exclude_recent`] (50) history events — matched by id, ISRC **or**
//! normalized (artist, title), so a "Remastered 2011" or "(Live)" version of a song you
//! just heard is excluded too. Candidates are deduplicated by the same three keys;
//! when two versions collide, the one from the closer source wins.
//! [`normalize_title`] strips version decorations (remaster, live, radio edit,
//! mono/stereo, deluxe, feat., …) but keeps *remix / acoustic / instrumental*
//! variants distinct, since those are genuinely different listens.
//!
//! ## 3. Score
//!
//! ```text
//! score = 1.6·genre_jaccard(seed, cand)            // sound alike? ("Music" ignored)
//!       + 1.2·proximity(source)                    // how close is the source to the seed
//!       + 1.0·artist_affinity(history)  ∈ (-1, 1)  // you like / dislike this artist
//!       + 0.4·mean genre_affinity(history)         // you like this kind of music
//!       + 0.3·[never heard this artist]            // exploration bonus
//!       − 0.8·min(recent skips of artist, 3)       // you skipped them lately
//! ```
//! Affinities use exponential time decay (30-day half-life, see `history.rs`).
//! [`score`] returns the full [`Score`] breakdown so the UI can explain a pick.
//!
//! ## 4. Sample with diversity constraints
//!
//! Picks are drawn **without replacement** from `softmax(score / T)` (T = 0.35) using
//! `fastrand` seeded with `rng_seed`, so the same inputs always give the same mix
//! (tests rely on this) while different seeds give fresh but still on-taste results.
//! While sampling:
//! - never the same artist twice in a row (the seed counts as the previous track);
//!   relaxed only when nothing else is left;
//! - at most [`Tuning::max_per_artist`] (2) songs per artist per batch;
//! - an artist already picked once in the batch gets a soft −0.5 penalty.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::history::{History, normalize_artist, now_unix};
use crate::model::TrackInfo;

/// Where a candidate came from; determines its proximity to the seed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub enum Source {
    /// Top songs of the seed's own artist.
    SeedArtist,
    /// Top songs of a similar artist; `rank` 0 = most similar.
    SimilarArtist { rank: u32 },
    /// `/v1/me/recommendations`.
    Recommendations,
    /// `/v1/me/history/heavy-rotation`.
    HeavyRotation,
    /// `/v1/me/recent/played/tracks`.
    RecentlyPlayed,
    #[default]
    Unknown,
}

impl Source {
    /// Proximity to the seed in `[0, 1]`.
    pub fn proximity(self) -> f32 {
        match self {
            Source::SimilarArtist { rank } => (1.0 - 0.05 * rank as f32).max(0.45),
            Source::SeedArtist => 0.7,
            Source::Recommendations => 0.35,
            Source::HeavyRotation => 0.3,
            Source::RecentlyPlayed => 0.2,
            Source::Unknown => 0.0,
        }
    }
}

/// A song that could be played next.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Candidate {
    /// Catalog id (library songs are mapped to their catalog id when known).
    pub id: String,
    pub name: String,
    pub artist: String,
    pub artist_id: String,
    pub genres: Vec<String>,
    pub isrc: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub duration_ms: u64,
    /// Artwork template URL with `{w}`/`{h}`.
    #[serde(default)]
    pub artwork_url: String,
    #[serde(default)]
    pub source: Source,
}

impl Candidate {
    /// Convert to a [`TrackInfo`] (e.g. to seed the next mix or show in the queue).
    pub fn to_track(&self) -> TrackInfo {
        TrackInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            artist: self.artist.clone(),
            album: self.album.clone(),
            artwork_url: self.artwork_url.clone(),
            duration_ms: self.duration_ms,
            isrc: self.isrc.clone(),
            genres: self.genres.clone(),
            artist_id: self.artist_id.clone(),
            album_id: String::new(),
            catalog_id: String::new(),
        }
    }
}

/// What a request's response contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestKind {
    /// Artists: parse with [`parse_similar_artists`], then call [`top_songs_requests`].
    SimilarArtists,
    /// Songs (possibly nested): parse with [`ApiRequest::parse`] / [`parse_candidates`].
    Songs,
}

/// One Apple Music API call for the engine's `api` command (`path` + `params`).
#[derive(Debug, Clone, PartialEq)]
pub struct ApiRequest {
    /// API path, e.g. `/v1/catalog/us/artists/123/view/top-songs`. Uses
    /// `{{storefrontId}}` when no storefront is known (the engine substitutes it).
    pub path: String,
    /// Query params object.
    pub params: Value,
    pub kind: RequestKind,
    /// Tag applied to candidates parsed from this response.
    pub source: Source,
}

impl ApiRequest {
    /// Parse this request's response into candidates tagged with `self.source`.
    /// Returns nothing for [`RequestKind::SimilarArtists`].
    pub fn parse(&self, json: &Value) -> Vec<Candidate> {
        if self.kind != RequestKind::Songs {
            return Vec::new();
        }
        let mut c = parse_candidates(json);
        for x in &mut c {
            x.source = self.source;
        }
        c
    }
}

/// A similar artist from stage 1.
#[derive(Debug, Clone, PartialEq)]
pub struct SimilarArtist {
    pub id: String,
    pub name: String,
    pub genres: Vec<String>,
    /// Position in Apple's similarity list (0 = most similar).
    pub rank: u32,
}

fn storefront_or_placeholder(sf: &str) -> &str {
    if sf.trim().is_empty() { "{{storefrontId}}" } else { sf.trim() }
}

fn is_catalog_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())
}

/// Stage 1 requests for `seed`. Artist-based requests are included only when the seed
/// has a catalog `artist_id`. `storefront` may be empty (→ `{{storefrontId}}`).
pub fn candidate_requests(seed: &TrackInfo, storefront: &str) -> Vec<ApiRequest> {
    let sf = storefront_or_placeholder(storefront);
    let mut v = Vec::new();
    if is_catalog_id(&seed.artist_id) {
        let base = format!("/v1/catalog/{sf}/artists/{}/view", seed.artist_id);
        v.push(ApiRequest {
            path: format!("{base}/similar-artists"),
            params: json!({"limit": 15}),
            kind: RequestKind::SimilarArtists,
            source: Source::Unknown,
        });
        v.push(ApiRequest {
            path: format!("{base}/top-songs"),
            params: json!({"limit": 20}),
            kind: RequestKind::Songs,
            source: Source::SeedArtist,
        });
    }
    v.push(ApiRequest {
        path: "/v1/me/recommendations".into(),
        params: json!({"limit": 10}),
        kind: RequestKind::Songs,
        source: Source::Recommendations,
    });
    v.push(ApiRequest {
        path: "/v1/me/history/heavy-rotation".into(),
        params: json!({"limit": 10}),
        kind: RequestKind::Songs,
        source: Source::HeavyRotation,
    });
    v.push(ApiRequest {
        path: "/v1/me/recent/played/tracks".into(),
        params: json!({"limit": 30, "types": "songs,library-songs"}),
        kind: RequestKind::Songs,
        source: Source::RecentlyPlayed,
    });
    v
}

/// Stage 2: top-songs requests for up to `max_artists` of `similar`, sampled
/// (deterministically from `rng_seed`) with weight `1 / (1 + 0.3·rank)` so the
/// closest artists are likely but not guaranteed. Artists `hist` shows were skipped
/// repeatedly lately are left out.
pub fn top_songs_requests(
    similar: &[SimilarArtist],
    storefront: &str,
    max_artists: usize,
    hist: &History,
    rng_seed: u64,
) -> Vec<ApiRequest> {
    let sf = storefront_or_placeholder(storefront);
    let mut rng = fastrand::Rng::with_seed(rng_seed);
    let mut pool: Vec<&SimilarArtist> = similar
        .iter()
        .filter(|a| is_catalog_id(&a.id) && hist.recent_skips(&a.name, 30) < 2)
        .collect();
    let mut out = Vec::new();
    while out.len() < max_artists && !pool.is_empty() {
        let w: Vec<f64> = pool.iter().map(|a| 1.0 / (1.0 + 0.3 * a.rank as f64)).collect();
        let i = weighted_index(&w, &mut rng);
        let a = pool.remove(i);
        out.push(ApiRequest {
            path: format!("/v1/catalog/{sf}/artists/{}/view/top-songs", a.id),
            params: json!({"limit": 10}),
            kind: RequestKind::Songs,
            source: Source::SimilarArtist { rank: a.rank },
        });
    }
    out
}

fn weighted_index(w: &[f64], rng: &mut fastrand::Rng) -> usize {
    let total: f64 = w.iter().sum();
    let mut x = rng.f64() * total;
    for (i, wi) in w.iter().enumerate() {
        if x < *wi {
            return i;
        }
        x -= wi;
    }
    w.len() - 1
}

fn str_at<'a>(v: &'a Value, ptr: &str) -> &'a str {
    v.pointer(ptr).and_then(Value::as_str).unwrap_or_default()
}

fn genres_of(attrs: &Value) -> Vec<String> {
    attrs
        .get("genreNames")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
        .unwrap_or_default()
}

fn walk<'a>(v: &'a Value, f: &mut impl FnMut(&'a Value)) {
    match v {
        Value::Object(m) => {
            f(v);
            for x in m.values() {
                walk(x, f);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| walk(x, f)),
        _ => {}
    }
}

/// Extract song candidates from any Apple Music API response: `songs` and
/// `library-songs` resources anywhere in the tree (top-level `data`, `results`,
/// `views`, playlist/album `relationships.tracks`, recommendation `contents`…).
/// Songs without attributes or without `playParams` (not streamable) are skipped.
/// Library songs use `playParams.catalogId` as id when present. Not deduplicated
/// (see [`rank`]). `source` is [`Source::Unknown`].
pub fn parse_candidates(json: &Value) -> Vec<Candidate> {
    let mut out = Vec::new();
    walk(json, &mut |v| {
        let ty = str_at(v, "/type");
        if ty != "songs" && ty != "library-songs" {
            return;
        }
        let Some(attrs) = v.get("attributes") else { return };
        let name = str_at(attrs, "/name");
        if name.is_empty() || attrs.get("playParams").is_none() {
            return;
        }
        let catalog = str_at(attrs, "/playParams/catalogId");
        let id = if !catalog.is_empty() { catalog } else { str_at(v, "/id") };
        if id.is_empty() {
            return;
        }
        out.push(Candidate {
            id: id.to_string(),
            name: name.to_string(),
            artist: str_at(attrs, "/artistName").to_string(),
            artist_id: str_at(v, "/relationships/artists/data/0/id").to_string(),
            genres: genres_of(attrs),
            isrc: str_at(attrs, "/isrc").to_string(),
            album: str_at(attrs, "/albumName").to_string(),
            duration_ms: attrs.get("durationInMillis").and_then(Value::as_u64).unwrap_or(0),
            artwork_url: str_at(attrs, "/artwork/url").to_string(),
            source: Source::Unknown,
        });
    });
    out
}

/// Extract artists (in order, ranked 0..) from a similar-artists response
/// (`data` of a `view`, or `views["similar-artists"].data`). Duplicates are dropped.
pub fn parse_similar_artists(json: &Value) -> Vec<SimilarArtist> {
    let mut out: Vec<SimilarArtist> = Vec::new();
    let mut seen = HashSet::new();
    walk(json, &mut |v| {
        if str_at(v, "/type") != "artists" {
            return;
        }
        let id = str_at(v, "/id");
        let Some(attrs) = v.get("attributes") else { return };
        if id.is_empty() || !seen.insert(id.to_string()) {
            return;
        }
        out.push(SimilarArtist {
            id: id.to_string(),
            name: str_at(attrs, "/name").to_string(),
            genres: genres_of(attrs),
            rank: out.len() as u32,
        });
    });
    out
}

const VERSION_WORDS: &[&str] = &[
    "remaster", "remastered", "live", "version", "edit", "mono", "stereo", "deluxe", "explicit",
    "clean", "anniversary", "bonus", "single", "radio", "mix", "expanded", "edition", "unplugged",
];
/// Words that mark a version tag only when they open the bracket/suffix (`(feat. X)`).
const LEADING_WORDS: &[&str] = &["feat", "feat.", "ft", "ft.", "featuring", "with"];
const DISTINCT_WORDS: &[&str] = &["remix", "acoustic", "instrumental", "cappella", "karaoke", "slowed", "sped", "reverb"];

fn is_version_tag(seg: &str) -> bool {
    let words: Vec<&str> = seg
        .split(|c: char| c.is_whitespace() || c == '-' || c == '/')
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '.'))
        .filter(|w| !w.is_empty())
        .collect();
    if words.iter().any(|w| DISTINCT_WORDS.iter().any(|d| w.starts_with(d))) {
        return false;
    }
    if words.first().is_some_and(|w| LEADING_WORDS.contains(w)) {
        return true;
    }
    words.iter().any(|w| VERSION_WORDS.contains(w) || w.starts_with("remaster"))
}

/// Normalize a song title for duplicate detection: lowercase, version decorations
/// removed (`(Live)`, `[2011 Remaster]`, `- Radio Edit`, `(feat. X)` …), punctuation
/// dropped, whitespace collapsed. Remix/acoustic/instrumental tags are kept so those
/// variants stay distinct.
pub fn normalize_title(title: &str) -> String {
    let lower = title.to_lowercase();
    // Remove bracketed segments that are version tags.
    let mut s = String::with_capacity(lower.len());
    let mut rest = lower.as_str();
    while let Some(open) = rest.find(['(', '[']) {
        let close_ch = if rest.as_bytes()[open] == b'(' { ')' } else { ']' };
        match rest[open + 1..].find(close_ch) {
            Some(rel) => {
                let inner = &rest[open + 1..open + 1 + rel];
                s.push_str(&rest[..open]);
                if !is_version_tag(inner) {
                    s.push(' ');
                    s.push_str(inner);
                    s.push(' ');
                }
                rest = &rest[open + 1 + rel + 1..];
            }
            None => break,
        }
    }
    s.push_str(rest);
    // Remove " - suffix" segments that are version tags.
    let mut parts: Vec<&str> = s.split(" - ").collect();
    while parts.len() > 1 && is_version_tag(parts[parts.len() - 1]) {
        parts.pop();
    }
    let s = parts.join(" ");
    // Drop inline "feat. X" without brackets.
    let s = match s.find(" feat. ").or_else(|| s.find(" ft. ")) {
        Some(i) => s[..i].to_string(),
        None => s,
    };
    s.chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Dedupe key from (artist, title).
pub fn song_key(artist: &str, title: &str) -> String {
    format!("{}\u{1f}{}", normalize_artist(artist), normalize_title(title))
}

/// Tunable knobs. `Tuning::default()` is what [`rank`] uses.
#[derive(Debug, Clone, PartialEq)]
pub struct Tuning {
    pub w_genre: f32,
    pub w_proximity: f32,
    pub w_affinity: f32,
    pub w_genre_affinity: f32,
    pub explore_bonus: f32,
    pub skip_penalty: f32,
    /// Soft penalty per earlier pick of the same artist within the batch.
    pub repeat_penalty: f32,
    /// Softmax temperature (lower = greedier).
    pub temperature: f32,
    /// Exclude songs among this many most recent history events.
    pub exclude_recent: usize,
    /// Window (history events) for "recently skipped".
    pub skip_window: usize,
    pub max_per_artist: usize,
}

impl Default for Tuning {
    fn default() -> Self {
        Tuning {
            w_genre: 1.6,
            w_proximity: 1.2,
            w_affinity: 1.0,
            w_genre_affinity: 0.4,
            explore_bonus: 0.3,
            skip_penalty: 0.8,
            repeat_penalty: 0.5,
            temperature: 0.35,
            exclude_recent: 50,
            skip_window: 30,
            max_per_artist: 2,
        }
    }
}

/// Score breakdown for one candidate (each term already weighted).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Score {
    pub genre: f32,
    pub proximity: f32,
    pub affinity: f32,
    pub genre_affinity: f32,
    pub exploration: f32,
    pub skip_penalty: f32,
    pub total: f32,
}

fn genre_set(g: &[String]) -> HashSet<String> {
    g.iter().map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty() && x != "music").collect()
}

/// Jaccard similarity of two genre lists, ignoring the generic "Music" genre.
/// Returns 0.3 (neutral-ish) when either side has no genre information.
pub fn genre_jaccard(a: &[String], b: &[String]) -> f32 {
    let (a, b) = (genre_set(a), genre_set(b));
    if a.is_empty() || b.is_empty() {
        return 0.3;
    }
    let inter = a.intersection(&b).count() as f32;
    let union = a.union(&b).count() as f32;
    inter / union
}

/// Score one candidate against `seed` (no exclusion/diversity logic here).
pub fn score(seed: &TrackInfo, c: &Candidate, hist: &History, t: &Tuning, now: i64) -> Score {
    let genre = t.w_genre * genre_jaccard(&seed.genres, &c.genres);
    let proximity = t.w_proximity * c.source.proximity();
    let affinity = t.w_affinity * hist.artist_affinity_at(&c.artist, now);
    let gs = genre_set(&c.genres);
    let genre_affinity = if gs.is_empty() {
        0.0
    } else {
        t.w_genre_affinity * gs.iter().map(|g| hist.genre_affinity_at(g, now)).sum::<f32>() / gs.len() as f32
    };
    let exploration = if hist.knows_artist(&c.artist) { 0.0 } else { t.explore_bonus };
    let skips = hist.recent_skips(&c.artist, t.skip_window).min(3) as f32;
    let skip_penalty = -t.skip_penalty * skips;
    Score {
        genre,
        proximity,
        affinity,
        genre_affinity,
        exploration,
        skip_penalty,
        total: genre + proximity + affinity + genre_affinity + exploration + skip_penalty,
    }
}

/// Rank candidates and return up to `n` picks in play order. See the module docs.
/// Deterministic for a given `rng_seed` (and history contents).
pub fn rank(seed: &TrackInfo, cands: Vec<Candidate>, hist: &History, n: usize, rng_seed: u64) -> Vec<Candidate> {
    rank_with(seed, cands, hist, n, rng_seed, &Tuning::default(), now_unix())
}

/// Remove excluded candidates (seed, recent history) and collapse duplicates
/// (same id, ISRC, or normalized artist+title), keeping the closest-source version.
pub fn filter_and_dedupe(seed: &TrackInfo, cands: Vec<Candidate>, hist: &History, exclude_recent: usize) -> Vec<Candidate> {
    let mut ex_ids: HashSet<String> = HashSet::new();
    let mut ex_isrc: HashSet<String> = HashSet::new();
    let mut ex_keys: HashSet<String> = HashSet::new();
    ex_ids.insert(seed.id.clone());
    if !seed.isrc.is_empty() {
        ex_isrc.insert(seed.isrc.clone());
    }
    ex_keys.insert(song_key(&seed.artist, &seed.name));
    for e in hist.recent(exclude_recent) {
        ex_ids.insert(e.id.clone());
        if !e.isrc.is_empty() {
            ex_isrc.insert(e.isrc.clone());
        }
        if !e.name.is_empty() {
            ex_keys.insert(song_key(&e.artist, &e.name));
        }
    }

    let mut out: Vec<Candidate> = Vec::new();
    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut by_isrc: HashMap<String, usize> = HashMap::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for c in cands {
        if c.id.is_empty() || ex_ids.contains(&c.id) || (!c.isrc.is_empty() && ex_isrc.contains(&c.isrc)) {
            continue;
        }
        let key = song_key(&c.artist, &c.name);
        if ex_keys.contains(&key) {
            continue;
        }
        let dup = by_id
            .get(&c.id)
            .or_else(|| if c.isrc.is_empty() { None } else { by_isrc.get(&c.isrc) })
            .or_else(|| by_key.get(&key))
            .copied();
        let idx = match dup {
            Some(i) => {
                let old = &mut out[i];
                if c.source.proximity() > old.source.proximity() {
                    let (genres, isrc) = (std::mem::take(&mut old.genres), std::mem::take(&mut old.isrc));
                    *old = c;
                    if old.genres.is_empty() {
                        old.genres = genres;
                    }
                    if old.isrc.is_empty() {
                        old.isrc = isrc;
                    }
                } else {
                    if old.genres.is_empty() {
                        old.genres = c.genres;
                    }
                    if old.isrc.is_empty() {
                        old.isrc = c.isrc;
                    }
                }
                i
            }
            None => {
                out.push(c);
                out.len() - 1
            }
        };
        let c = &out[idx];
        by_id.insert(c.id.clone(), idx);
        if !c.isrc.is_empty() {
            by_isrc.insert(c.isrc.clone(), idx);
        }
        by_key.insert(key, idx);
    }
    out
}

/// [`rank`] with explicit tuning and clock.
pub fn rank_with(
    seed: &TrackInfo,
    cands: Vec<Candidate>,
    hist: &History,
    n: usize,
    rng_seed: u64,
    t: &Tuning,
    now: i64,
) -> Vec<Candidate> {
    let pool = filter_and_dedupe(seed, cands, hist, t.exclude_recent);
    let mut pool: Vec<(Candidate, f32, String)> = pool
        .into_iter()
        .map(|c| {
            let s = score(seed, &c, hist, t, now).total;
            let a = normalize_artist(&c.artist);
            (c, s, a)
        })
        .collect();

    let mut rng = fastrand::Rng::with_seed(rng_seed);
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut prev = normalize_artist(&seed.artist);
    let mut out = Vec::with_capacity(n);
    let temp = t.temperature.max(1e-3) as f64;

    while out.len() < n && !pool.is_empty() {
        let under_cap = |a: &String| counts.get(a).copied().unwrap_or(0) < t.max_per_artist;
        let mut eligible: Vec<usize> = (0..pool.len()).filter(|&i| under_cap(&pool[i].2) && pool[i].2 != prev).collect();
        if eligible.is_empty() {
            eligible = (0..pool.len()).filter(|&i| under_cap(&pool[i].2)).collect();
        }
        if eligible.is_empty() {
            break;
        }
        let adj: Vec<f64> = eligible
            .iter()
            .map(|&i| {
                let c = counts.get(&pool[i].2).copied().unwrap_or(0) as f32;
                (pool[i].1 - t.repeat_penalty * c) as f64
            })
            .collect();
        let max = adj.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
        let w: Vec<f64> = adj.iter().map(|s| ((s - max) / temp).exp()).collect();
        let pick = eligible[weighted_index(&w, &mut rng)];
        let (c, _, a) = pool.remove(pick);
        *counts.entry(a.clone()).or_default() += 1;
        prev = a;
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn seed() -> TrackInfo {
        TrackInfo {
            id: "100".into(),
            name: "Midnight City".into(),
            artist: "M83".into(),
            artist_id: "1111".into(),
            isrc: "FRX111100001".into(),
            genres: vec!["Electronic".into(), "Music".into(), "Synthpop".into()],
            duration_ms: 240_000,
            ..Default::default()
        }
    }

    fn cand(id: &str, name: &str, artist: &str, genres: &[&str], source: Source) -> Candidate {
        Candidate {
            id: id.into(),
            name: name.into(),
            artist: artist.into(),
            artist_id: format!("a-{artist}"),
            genres: genres.iter().map(|s| s.to_string()).collect(),
            isrc: format!("ISRC{id}"),
            source,
            ..Default::default()
        }
    }

    fn sim(rank: u32) -> Source {
        Source::SimilarArtist { rank }
    }

    fn pool() -> Vec<Candidate> {
        let mut v = Vec::new();
        let artists = ["Tame Impala", "CHVRCHES", "Phoenix", "Washed Out", "Neon Indian", "Metallica", "Slayer"];
        for (ai, a) in artists.iter().enumerate() {
            let genres: &[&str] = if ai >= 5 { &["Metal", "Music"] } else { &["Electronic", "Synthpop", "Music"] };
            let src = if ai >= 5 { Source::Recommendations } else { sim(ai as u32) };
            for k in 0..4 {
                v.push(cand(&format!("{ai}{k}"), &format!("{a} song {k}"), a, genres, src));
            }
        }
        v
    }

    fn rank_t(cands: Vec<Candidate>, hist: &History, n: usize, rng: u64) -> Vec<Candidate> {
        rank_with(&seed(), cands, hist, n, rng, &Tuning::default(), NOW)
    }

    #[test]
    fn title_normalization() {
        let n = normalize_title;
        assert_eq!(n("Midnight City"), "midnight city");
        assert_eq!(n("Midnight City (Remastered 2011)"), n("Midnight City"));
        assert_eq!(n("Midnight City - 2011 Remaster"), n("Midnight City"));
        assert_eq!(n("Midnight City (Live)"), n("Midnight City"));
        assert_eq!(n("Midnight City [Live at Wembley]"), n("Midnight City"));
        assert_eq!(n("Midnight City - Radio Edit"), n("Midnight City"));
        assert_eq!(n("Midnight City (feat. Someone)"), n("Midnight City"));
        assert_eq!(n("Midnight City feat. Someone"), n("Midnight City"));
        assert_eq!(n("Midnight City - Mono Version"), n("Midnight City"));
        assert_eq!(n("Midnight City!"), n("midnight   city"));
        assert_ne!(n("Midnight City (Eric Prydz Remix)"), n("Midnight City"));
        assert_ne!(n("Midnight City - Acoustic"), n("Midnight City"));
        assert_ne!(n("Midnight City (Instrumental)"), n("Midnight City"));
        // Non-version parentheticals are part of the title.
        assert_ne!(n("(I Can't Get No) Satisfaction"), n("Satisfaction"));
        assert_eq!(n("Live Forever"), "live forever");
        assert_eq!(n("Unclosed (paren"), "unclosed paren");
    }

    #[test]
    fn jaccard() {
        let g = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(genre_jaccard(&g(&["Pop", "Music"]), &g(&["pop"])), 1.0);
        assert_eq!(genre_jaccard(&g(&["Pop", "Rock"]), &g(&["Pop", "Jazz"])), 1.0 / 3.0);
        assert_eq!(genre_jaccard(&g(&["Pop"]), &g(&["Metal", "Music"])), 0.0);
        assert_eq!(genre_jaccard(&g(&["Music"]), &g(&["Pop"])), 0.3);
    }

    #[test]
    fn requests_stage1() {
        let r = candidate_requests(&seed(), "in");
        assert_eq!(r[0].path, "/v1/catalog/in/artists/1111/view/similar-artists");
        assert_eq!(r[0].kind, RequestKind::SimilarArtists);
        assert_eq!(r[1].path, "/v1/catalog/in/artists/1111/view/top-songs");
        assert_eq!(r[1].source, Source::SeedArtist);
        let paths: Vec<_> = r.iter().map(|x| x.path.as_str()).collect();
        assert!(paths.contains(&"/v1/me/recommendations"));
        assert!(paths.contains(&"/v1/me/history/heavy-rotation"));
        assert!(paths.contains(&"/v1/me/recent/played/tracks"));

        let r = candidate_requests(&seed(), "");
        assert!(r[0].path.contains("/catalog/{{storefrontId}}/"));

        let mut s = seed();
        s.artist_id = "r.abc".into(); // library artist id: no catalog view
        let r = candidate_requests(&s, "us");
        assert!(r.iter().all(|x| x.path.starts_with("/v1/me/")));
        assert_eq!(r.len(), 3);
    }

    #[test]
    fn requests_stage2() {
        let similar: Vec<SimilarArtist> = (0..10)
            .map(|i| SimilarArtist { id: format!("{}", 500 + i), name: format!("A{i}"), genres: vec![], rank: i })
            .collect();
        let h = History::in_memory();
        let r = top_songs_requests(&similar, "us", 4, &h, 7);
        assert_eq!(r.len(), 4);
        assert_eq!(r, top_songs_requests(&similar, "us", 4, &h, 7));
        let ids: HashSet<_> = r.iter().map(|x| x.path.clone()).collect();
        assert_eq!(ids.len(), 4);
        for x in &r {
            assert!(x.path.starts_with("/v1/catalog/us/artists/5") && x.path.ends_with("/view/top-songs"));
            assert!(matches!(x.source, Source::SimilarArtist { .. }));
        }
        // Rank 0 is picked far more often than rank 9 across seeds.
        let (mut first, mut last) = (0, 0);
        for s in 0..300 {
            let r = top_songs_requests(&similar, "us", 3, &h, s);
            first += r.iter().filter(|x| x.path.contains("/500/")).count();
            last += r.iter().filter(|x| x.path.contains("/509/")).count();
        }
        assert!(first > last * 2, "{first} vs {last}");
        assert_eq!(top_songs_requests(&similar, "us", 50, &h, 1).len(), 10);

        // Repeatedly skipped similar artist is excluded.
        let mut h = History::in_memory();
        let t = TrackInfo { id: "x".into(), artist: "A0".into(), ..Default::default() };
        h.record_skip_at(&t, 2.0, NOW);
        h.record_skip_at(&t, 2.0, NOW);
        for s in 0..20 {
            assert!(top_songs_requests(&similar, "us", 9, &h, s).iter().all(|x| !x.path.contains("/500/")));
        }
    }

    #[test]
    fn parse_songs_everywhere() {
        let j: Value = serde_json::from_str(
            r#"{
            "data": [
              {"id":"1","type":"songs","attributes":{"name":"One","artistName":"A","albumName":"Al",
                "genreNames":["Pop","Music"],"isrc":"I1","durationInMillis":1000,
                "artwork":{"url":"https://x/{w}x{h}bb.jpg"},"playParams":{"id":"1","kind":"song"}},
               "relationships":{"artists":{"data":[{"id":"77","type":"artists"}]}}},
              {"id":"2","type":"songs","attributes":{"name":"Unavailable","artistName":"A"}},
              {"id":"3","type":"songs","href":"/v1/catalog/us/songs/3"},
              {"id":"p.1","type":"playlists","attributes":{"name":"PL"},
               "relationships":{"tracks":{"data":[
                 {"id":"4","type":"songs","attributes":{"name":"Four","artistName":"B","playParams":{"id":"4"}}},
                 {"id":"i.XYZ","type":"library-songs","attributes":{"name":"Five","artistName":"C",
                   "playParams":{"id":"i.XYZ","isLibrary":true,"catalogId":"5"}}},
                 {"id":"i.UPL","type":"library-songs","attributes":{"name":"Upload","artistName":"D",
                   "playParams":{"id":"i.UPL","isLibrary":true}}}
               ]}}},
              {"id":"9","type":"albums","attributes":{"name":"Album","playParams":{"id":"9"}}}
            ],
            "results":{"songs":{"data":[{"id":"6","type":"songs","attributes":{"name":"Six","artistName":"E","playParams":{}}}]}}
        }"#,
        )
        .unwrap();
        let c = parse_candidates(&j);
        let ids: Vec<_> = c.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, vec!["1", "4", "5", "i.UPL", "6"]);
        let one = &c[0];
        assert_eq!(one.name, "One");
        assert_eq!(one.artist_id, "77");
        assert_eq!(one.isrc, "I1");
        assert_eq!(one.genres, vec!["Pop", "Music"]);
        assert_eq!(one.duration_ms, 1000);
        assert_eq!(one.album, "Al");
        assert!(one.artwork_url.contains("{w}"));
        assert_eq!(one.to_track().artist_id, "77");

        let req = ApiRequest { path: String::new(), params: Value::Null, kind: RequestKind::Songs, source: sim(2) };
        assert!(req.parse(&j).iter().all(|x| x.source == sim(2)));
        let req = ApiRequest { kind: RequestKind::SimilarArtists, ..req };
        assert!(req.parse(&j).is_empty());
        assert!(parse_candidates(&Value::Null).is_empty());
    }

    #[test]
    fn parse_artists_both_shapes() {
        let view: Value = serde_json::from_str(
            r#"{"data":[{"id":"10","type":"artists","attributes":{"name":"X","genreNames":["Pop"]}},
                        {"id":"11","type":"artists","attributes":{"name":"Y"}},
                        {"id":"10","type":"artists","attributes":{"name":"X"}}]}"#,
        )
        .unwrap();
        let a = parse_similar_artists(&view);
        assert_eq!(a.len(), 2);
        assert_eq!((a[0].id.as_str(), a[0].rank, a[1].rank), ("10", 0, 1));
        assert_eq!(a[0].genres, vec!["Pop"]);
        let views: Value = serde_json::from_str(
            r#"{"data":[{"id":"1","type":"artists-NOT","views":{"similar-artists":{"data":[
                {"id":"20","type":"artists","attributes":{"name":"Z"}}]}}}]}"#,
        )
        .unwrap();
        assert_eq!(parse_similar_artists(&views)[0].name, "Z");
    }

    #[test]
    fn deterministic_and_seed_sensitive() {
        let h = History::in_memory();
        let a = rank_t(pool(), &h, 10, 42);
        let b = rank_t(pool(), &h, 10, 42);
        assert_eq!(a, b);
        let differs = (0..10).any(|s| rank_t(pool(), &h, 10, s) != a);
        assert!(differs);
        assert_eq!(a.len(), 10);
    }

    #[test]
    fn excludes_seed_recent_and_dupes() {
        let s = seed();
        let mut h = History::in_memory();
        // Played recently: id 00, and a remastered version of "Phoenix song 0" via title.
        h.record_play_at(&TrackInfo { id: "00".into(), name: "Tame Impala song 0".into(), artist: "Tame Impala".into(), ..Default::default() }, 100.0, true, NOW);
        h.record_play_at(&TrackInfo { id: "zzz".into(), name: "Phoenix song 0 (Remastered)".into(), artist: "Phoenix".into(), ..Default::default() }, 100.0, true, NOW);
        let mut c = pool();
        c.push(cand("100", "Midnight City", "M83", &["Electronic"], Source::SeedArtist)); // seed id
        c.push(cand("101", "Midnight City - Live", "M83", &["Electronic"], Source::SeedArtist)); // seed title
        let mut same_isrc = cand("102", "Totally Different Name", "M83", &["Electronic"], Source::SeedArtist);
        same_isrc.isrc = s.isrc.clone();
        c.push(same_isrc);
        let out = rank_t(c, &h, 100, 1);
        let ids: HashSet<_> = out.iter().map(|x| x.id.as_str()).collect();
        for bad in ["100", "101", "102", "00", "20"] {
            assert!(!ids.contains(bad), "{bad} should be excluded");
        }
    }

    #[test]
    fn exclusion_window_is_50() {
        let mut h = History::in_memory();
        h.record_play_at(&TrackInfo { id: "10".into(), name: "x".into(), artist: "Z".into(), ..Default::default() }, 100.0, true, NOW);
        for i in 0..50 {
            h.record_play_at(&TrackInfo { id: format!("f{i}"), name: format!("f{i}"), artist: "F".into(), ..Default::default() }, 100.0, true, NOW);
        }
        let c = vec![cand("10", "Ten", "Q", &[], sim(0)), cand("11", "Eleven", "R", &[], sim(0))];
        assert_eq!(rank_t(c, &h, 5, 1).len(), 2, "event 51 back is no longer excluded");
    }

    #[test]
    fn dedupe_prefers_closer_source() {
        let mut far = cand("1", "Song (Live)", "Phoenix", &[], Source::RecentlyPlayed);
        far.isrc = String::new();
        let near = cand("2", "Song - 2009 Remaster", "Phoenix", &["Pop"], sim(0));
        let by_isrc_a = cand("3", "Alpha", "X", &[], Source::Recommendations);
        let mut by_isrc_b = cand("4", "Alpha (Mono)", "X feat. Y", &[], sim(1));
        by_isrc_b.isrc = by_isrc_a.isrc.clone();
        let dup_id = cand("2", "Whatever", "Other", &[], Source::Unknown);
        let out = filter_and_dedupe(&seed(), vec![far, near, by_isrc_a, by_isrc_b, dup_id], &History::in_memory(), 50);
        let ids: Vec<_> = out.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, vec!["2", "4"]);
        assert_eq!(out[0].source, sim(0));
        // Different remix is not a dupe.
        let out = filter_and_dedupe(
            &seed(),
            vec![cand("1", "Song", "P", &[], sim(0)), cand("2", "Song (DJ Remix)", "P", &[], sim(0))],
            &History::in_memory(),
            50,
        );
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn diversity_constraints() {
        let h = History::in_memory();
        for rs in 0..50 {
            let out = rank_t(pool(), &h, 12, rs);
            let mut counts: HashMap<String, usize> = HashMap::new();
            let mut prev = normalize_artist("M83");
            for c in &out {
                let a = normalize_artist(&c.artist);
                assert_ne!(a, prev, "back-to-back artist with rng {rs}: {out:#?}");
                *counts.entry(a.clone()).or_default() += 1;
                prev = a;
            }
            assert!(counts.values().all(|&n| n <= 2));
        }
    }

    #[test]
    fn single_artist_pool_capped() {
        let c: Vec<_> = (0..6).map(|i| cand(&i.to_string(), &format!("t{i}"), "Solo", &[], sim(0))).collect();
        let out = rank_t(c, &History::in_memory(), 5, 3);
        assert_eq!(out.len(), 2, "max 2 per artist even if that returns fewer than n");
        assert!(rank_t(vec![], &History::in_memory(), 5, 3).is_empty());
        assert!(rank_t(pool(), &History::in_memory(), 0, 3).is_empty());
    }

    #[test]
    fn prefers_genre_match_and_proximity() {
        let h = History::in_memory();
        let (mut synth, mut metal) = (0, 0);
        for rs in 0..200 {
            for c in rank_t(pool(), &h, 5, rs) {
                if c.genres.iter().any(|g| g == "Metal") {
                    metal += 1;
                } else {
                    synth += 1;
                }
            }
        }
        assert!(synth > metal * 10, "synth {synth} metal {metal}");
    }

    #[test]
    fn history_shapes_ranking() {
        // Make the user love Metallica and hate Tame Impala (skipped recently).
        let mut h = History::in_memory();
        for i in 0..8 {
            h.record_play_at(&TrackInfo { id: format!("m{i}"), name: format!("m{i}"), artist: "Metallica".into(), genres: vec!["Metal".into()], ..Default::default() }, 300.0, true, NOW);
        }
        for i in 0..3 {
            h.record_skip_at(&TrackInfo { id: format!("t{i}"), name: format!("t{i}"), artist: "Tame Impala".into(), ..Default::default() }, 4.0, NOW);
        }
        let base = History::in_memory();
        let count = |h: &History, artist: &str| -> usize {
            (0..200).map(|rs| rank_t(pool(), h, 5, rs).iter().filter(|c| c.artist == artist).count()).sum()
        };
        assert!(count(&h, "Metallica") > count(&base, "Metallica") * 2);
        assert!(count(&h, "Tame Impala") * 4 < count(&base, "Tame Impala"));

        let t = Tuning::default();
        let s = score(&seed(), &cand("x", "x", "Tame Impala", &["Synthpop"], sim(0)), &h, &t, NOW);
        assert!(s.skip_penalty < -2.0 && s.affinity < 0.0 && s.exploration == 0.0);
        let s2 = score(&seed(), &cand("y", "y", "Brand New Artist", &["Synthpop"], sim(0)), &h, &t, NOW);
        assert_eq!(s2.exploration, t.explore_bonus);
        assert!((s2.total - (s2.genre + s2.proximity + s2.affinity + s2.genre_affinity + s2.exploration + s2.skip_penalty)).abs() < 1e-5);
    }

    #[test]
    fn exploration_bonus_breaks_ties() {
        // Two otherwise-identical artists; one already heard (neutral partial play), one new.
        let mut h = History::in_memory();
        h.record_skip_at(&TrackInfo { id: "o".into(), name: "o".into(), artist: "Old".into(), ..Default::default() }, 100.0, NOW - 400 * 86_400);
        let c = vec![cand("1", "a", "Old", &["Synthpop"], sim(0)), cand("2", "b", "New", &["Synthpop"], sim(0))];
        let new_first = (0..300).filter(|&rs| rank_t(c.clone(), &h, 1, rs)[0].artist == "New").count();
        assert!(new_first > 170, "{new_first}");
    }

    #[test]
    fn source_proximity_order() {
        assert!(sim(0).proximity() > Source::SeedArtist.proximity());
        assert!(sim(20).proximity() >= 0.45);
        assert!(Source::SeedArtist.proximity() > Source::Recommendations.proximity());
        assert!(Source::Recommendations.proximity() > Source::RecentlyPlayed.proximity());
        assert_eq!(Source::Unknown.proximity(), 0.0);
    }
}
