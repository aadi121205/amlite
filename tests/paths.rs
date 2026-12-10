//! XDG path handling + first-run behaviour of config/history/lastfm caches.
//! Single test in this binary because it mutates process env vars.

use amlite::config::{self, Config, DEFAULT_CONFIG_TOML};
use amlite::history::History;
use amlite::lastfm::LastFm;
use amlite::model::TrackInfo;

#[test]
fn xdg_dirs_and_first_run() {
    let root = std::env::temp_dir().join(format!("amlite-paths-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    // SAFETY: this is the only test in this binary; no other threads read env.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", root.join("cfg"));
        std::env::set_var("XDG_DATA_HOME", root.join("data"));
    }
    assert_eq!(config::config_dir(), root.join("cfg/amlite"));
    assert_eq!(config::data_dir(), root.join("data/amlite"));

    // First run writes the commented template.
    let c = Config::load();
    assert_eq!(c, Config::default());
    assert_eq!(std::fs::read_to_string(root.join("cfg/amlite/config.toml")).unwrap(), DEFAULT_CONFIG_TOML);

    // Saved changes are picked up.
    let mut c2 = c.clone();
    c2.apple.storefront = "in".into();
    c2.save().unwrap();
    assert_eq!(Config::load().storefront(), Some("in"));

    // History persists in data_dir.
    let mut h = History::load();
    h.record_play(&TrackInfo { id: "1".into(), artist: "A".into(), ..Default::default() }, 100.0, true);
    h.save().unwrap();
    assert!(root.join("data/amlite/history.json").exists());
    assert_eq!(History::load().recent_ids(5), vec!["1"]);

    // No cached Last.fm session yet.
    assert!(!LastFm::new(&c.lastfm).is_authenticated());

    // Relative XDG values are ignored.
    unsafe { std::env::set_var("XDG_CONFIG_HOME", "relative/path") };
    assert!(config::config_dir().is_absolute());

    let _ = std::fs::remove_dir_all(&root);
}
