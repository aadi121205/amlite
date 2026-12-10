//! End-to-end "Mix" pipeline with realistic Apple Music API response shapes:
//! stage 1 requests → similar artists → stage 2 requests → candidates → rank.

use std::collections::HashMap;

use amlite::history::History;
use amlite::model::TrackInfo;
use amlite::recommender::{self, RequestKind, Source};
use serde_json::{Value, json};

fn song(id: &str, name: &str, artist: &str, artist_id: &str, genres: &[&str], isrc: &str) -> Value {
    json!({
        "id": id, "type": "songs", "href": format!("/v1/catalog/us/songs/{id}"),
        "attributes": {
            "name": name, "artistName": artist, "albumName": format!("{artist} LP"),
            "genreNames": genres, "isrc": isrc, "durationInMillis": 210000,
            "artwork": {"url": "https://is1-ssl.mzstatic.com/image/thumb/x/{w}x{h}bb.jpg", "width": 3000, "height": 3000},
            "playParams": {"id": id, "kind": "song"}
        },
        "relationships": {"artists": {"data": [{"id": artist_id, "type": "artists"}]}}
    })
}

/// Fake engine: answers `api` requests from fixtures.
fn fake_api(path: &str) -> Value {
    let synth = ["Electronic", "Music", "Synthpop"];
    if path.ends_with("/artists/1111/view/similar-artists") {
        return json!({"data": [
            {"id": "2001", "type": "artists", "attributes": {"name": "CHVRCHES", "genreNames": ["Electronic"]}},
            {"id": "2002", "type": "artists", "attributes": {"name": "Phoenix", "genreNames": ["Alternative"]}},
            {"id": "2003", "type": "artists", "attributes": {"name": "Washed Out", "genreNames": ["Electronic"]}},
            {"id": "2004", "type": "artists", "attributes": {"name": "Neon Indian", "genreNames": ["Electronic"]}}
        ]});
    }
    if path.ends_with("/artists/1111/view/top-songs") {
        return json!({"data": [
            song("100", "Midnight City", "M83", "1111", &synth, "SEED"),
            song("101", "Wait", "M83", "1111", &synth, "M83-1"),
            song("102", "Outro", "M83", "1111", &synth, "M83-2"),
            song("103", "Midnight City (Live)", "M83", "1111", &synth, "M83-LIVE"),
        ]});
    }
    if let Some(rest) = path.strip_suffix("/view/top-songs") {
        let aid = rest.rsplit('/').next().unwrap();
        let name = match aid { "2001" => "CHVRCHES", "2002" => "Phoenix", "2003" => "Washed Out", _ => "Neon Indian" };
        let g: &[&str] = if aid == "2002" { &["Alternative", "Music"] } else { &synth };
        return json!({"data": (0..5).map(|k| song(&format!("{aid}{k}"), &format!("{name} hit {k}"), name, aid, g, &format!("{aid}-{k}"))).collect::<Vec<_>>()});
    }
    match path {
        "/v1/me/recommendations" => json!({"data": [{
            "id": "6-27s5hU6azhJY", "type": "personal-recommendation",
            "attributes": {"title": {"stringForDisplay": "Made for You"}},
            "relationships": {"contents": {"data": [{
                "id": "pl.pm-1", "type": "playlists", "attributes": {"name": "Chill Mix"},
                "relationships": {"tracks": {"data": [
                    song("900", "Chill One", "Tycho", "3001", &["Electronic", "Music"], "TY-1"),
                    // Same recording as a CHVRCHES top song (by ISRC) — must be deduped.
                    song("901", "CHVRCHES hit 0 - 2020 Remaster", "CHVRCHES", "2001", &synth, "2001-0"),
                ]}}
            }]}}
        }]}),
        "/v1/me/history/heavy-rotation" => json!({"data": [{"id": "1", "type": "albums", "attributes": {"name": "Album"}}]}),
        "/v1/me/recent/played/tracks" => json!({"data": [
            {"id": "i.LIB1", "type": "library-songs", "attributes": {"name": "Recent", "artistName": "Somebody",
              "genreNames": ["Pop"], "playParams": {"id": "i.LIB1", "kind": "song", "isLibrary": true, "catalogId": "555"}}}
        ]}),
        _ => json!({"errors": [{"status": "404"}]}),
    }
}

fn seed() -> TrackInfo {
    TrackInfo::from_item(&json!({
        "id": "100", "type": "song", "name": "Midnight City", "artist": "M83", "album": "Hurry Up, We're Dreaming",
        "artworkUrl": "https://x/{w}x{h}bb.jpg", "durationMs": 243000, "isrc": "SEED",
        "genres": ["Electronic", "Music", "Synthpop"], "artistId": "1111", "albumId": "1"
    }))
}

fn mix(hist: &History, rng_seed: u64) -> Vec<recommender::Candidate> {
    let seed = seed();
    let mut cands = Vec::new();
    let mut similar = Vec::new();
    for req in recommender::candidate_requests(&seed, "us") {
        let body = fake_api(&req.path);
        match req.kind {
            RequestKind::SimilarArtists => similar = recommender::parse_similar_artists(&body),
            RequestKind::Songs => cands.extend(req.parse(&body)),
        }
    }
    assert_eq!(similar.len(), 4);
    for req in recommender::top_songs_requests(&similar, "us", 3, hist, rng_seed) {
        cands.extend(req.parse(&fake_api(&req.path)));
    }
    recommender::rank(&seed, cands, hist, 8, rng_seed)
}

#[test]
fn full_pipeline() {
    let hist = History::in_memory();
    let picks = mix(&hist, 2024);
    assert_eq!(picks.len(), 8);
    assert_eq!(picks, mix(&hist, 2024), "deterministic");

    let mut per_artist: HashMap<&str, usize> = HashMap::new();
    for w in picks.windows(2) {
        assert_ne!(w[0].artist, w[1].artist);
    }
    assert_ne!(picks[0].artist, "M83", "no back-to-back with the seed artist");
    for p in &picks {
        *per_artist.entry(p.artist.as_str()).or_default() += 1;
        assert!(!["100", "103", "901"].contains(&p.id.as_str()), "seed/dupe leaked: {}", p.id);
        assert!(!p.artwork_url.is_empty());
        assert_ne!(p.source, Source::Unknown);
    }
    assert!(per_artist.values().all(|&n| n <= 2), "{per_artist:?}");
    // Picks convert cleanly to TrackInfo for the queue / next seed.
    let t = picks[0].to_track();
    assert_eq!(t.id, picks[0].id);
}

#[test]
fn mixes_vary_with_seed_but_stay_on_taste() {
    let hist = History::in_memory();
    let mut distinct = std::collections::HashSet::new();
    let mut synth = 0;
    let mut total = 0;
    for s in 0..40 {
        let picks = mix(&hist, s);
        distinct.insert(picks.iter().map(|p| p.id.clone()).collect::<Vec<_>>());
        for p in picks {
            total += 1;
            if p.genres.iter().any(|g| g == "Synthpop" || g == "Electronic") {
                synth += 1;
            }
        }
    }
    assert!(distinct.len() > 30, "only {} distinct mixes", distinct.len());
    assert!(synth * 10 > total * 7, "{synth}/{total} on-genre");
}
