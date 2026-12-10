//! `~/.config/amlite/config.toml` — shared by the Rust app and the Python engine.
//!
//! Every section and field has a serde default, so a partial (or empty) file
//! loads fine. On first run [`Config::load`] writes [`DEFAULT_CONFIG_TOML`],
//! a commented template, so users have something to edit.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The commented template written on first run. Parsing it yields `Config::default()`.
pub const DEFAULT_CONFIG_TOML: &str = r#"# amlite configuration
# Shared by the GTK app and the playback engine. Missing keys use defaults.

[apple]
allow_web_token = true         # no token below? sign-in fetches the music.apple.com web player's
developer_token = ""           # option A: paste a MusicKit developer token (JWT)
team_id = ""                   # option B: sign our own token from an Apple Developer key
key_id = ""
private_key_path = ""          # path to AuthKey_XXXX.p8
origin = "https://amlite.app/" # base URL the engine page is loaded under
storefront = ""                # override; empty = from account

[engine]
python = "python3"
widevine_path = ""             # empty = auto-detect (Chrome, Cider, chromium)

[playback]
autoplay = "mix"               # "off" | "apple" | "mix"
quality = "high"               # "high" (256 kbps AAC) | "standard" (64 kbps AAC, data saver)
crossfade = 6.0                # seconds of fade-out/fade-in between songs, 0 = off (max 12)

[ui]
low_memory = true              # software (cairo) rendering: ~50-100 MB less RAM, a bit more CPU
artwork_accent = true          # tint the accent colour with the playing song's artwork

[discord]
enabled = false
client_id = ""                 # your own Discord application id

[lastfm]
enabled = false
api_key = ""
api_secret = ""
username = ""
"#;

/// Top-level configuration (`config.toml`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub apple: AppleConfig,
    pub engine: EngineConfig,
    pub playback: PlaybackConfig,
    pub ui: UiConfig,
    pub discord: DiscordConfig,
    pub lastfm: LastfmConfig,
}

/// `[apple]` — developer token and storefront settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppleConfig {
    /// When no token is configured, let sign-in fetch the web player's public token.
    pub allow_web_token: bool,
    pub developer_token: String,
    pub team_id: String,
    pub key_id: String,
    pub private_key_path: String,
    pub origin: String,
    pub storefront: String,
}

impl Default for AppleConfig {
    fn default() -> Self {
        AppleConfig {
            allow_web_token: true,
            developer_token: String::new(),
            team_id: String::new(),
            key_id: String::new(),
            private_key_path: String::new(),
            origin: "https://amlite.app/".into(),
            storefront: String::new(),
        }
    }
}

/// `[engine]` — how to launch the Python playback engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EngineConfig {
    pub python: String,
    pub widevine_path: String,
}

impl Default for EngineConfig {
    fn default() -> Self {
        EngineConfig { python: "python3".into(), widevine_path: String::new() }
    }
}

/// What happens when the queue runs out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum Autoplay {
    /// Stop at the end of the queue.
    Off,
    /// MusicKit's own autoplay.
    Apple,
    /// amlite's recommender ("Mix"); see `recommender.rs`.
    #[default]
    Mix,
}

impl From<String> for Autoplay {
    /// Unknown values fall back to the default (`mix`) instead of failing the whole file.
    fn from(s: String) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "false" => Autoplay::Off,
            "apple" => Autoplay::Apple,
            _ => Autoplay::Mix,
        }
    }
}

impl From<Autoplay> for String {
    fn from(a: Autoplay) -> String {
        a.to_string()
    }
}

impl fmt::Display for Autoplay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Autoplay::Off => "off",
            Autoplay::Apple => "apple",
            Autoplay::Mix => "mix",
        })
    }
}

/// Streaming quality: MusicKit JS's `PlaybackBitrate`. The web player only has these two
/// AAC tiers (no lossless or Dolby Atmos outside Apple's FairPlay apps).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "String", into = "String")]
pub enum Quality {
    /// 256 kbps AAC (`PlaybackBitrate.HIGH`).
    #[default]
    High,
    /// 64 kbps AAC (`PlaybackBitrate.STANDARD`), a data saver.
    Standard,
}

impl Quality {
    /// The value used in config.toml and in the engine's `setQuality` command.
    pub fn as_str(self) -> &'static str {
        match self {
            Quality::High => "high",
            Quality::Standard => "standard",
        }
    }
}

impl From<String> for Quality {
    /// Unknown values fall back to the default (`high`) instead of failing the whole file.
    fn from(s: String) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "standard" | "low" | "64" => Quality::Standard,
            _ => Quality::High,
        }
    }
}

impl From<Quality> for String {
    fn from(q: Quality) -> String {
        q.as_str().to_owned()
    }
}

impl fmt::Display for Quality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `[playback]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaybackConfig {
    pub autoplay: Autoplay,
    pub quality: Quality,
    /// Seconds the engine fades out the end of a song and fades in the next; 0 = off, max 12.
    pub crossfade: f64,
}

pub const DEFAULT_CROSSFADE: f64 = 6.0;
pub const MAX_CROSSFADE: f64 = 12.0;

impl Default for PlaybackConfig {
    fn default() -> Self {
        PlaybackConfig { autoplay: Autoplay::default(), quality: Quality::default(), crossfade: DEFAULT_CROSSFADE }
    }
}

impl PlaybackConfig {
    /// The crossfade length the engine will use: clamped to 0..=12 s, invalid → default.
    pub fn crossfade_secs(&self) -> f64 {
        if self.crossfade.is_finite() { self.crossfade.clamp(0.0, MAX_CROSSFADE) } else { DEFAULT_CROSSFADE }
    }
}

/// `[ui]` — window rendering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Use GTK's cairo (software) renderer instead of GL/Vulkan: much less RAM, more CPU.
    pub low_memory: bool,
    /// Tint the accent colour with the playing song's artwork.
    pub artwork_accent: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig { low_memory: true, artwork_accent: true }
    }
}

/// `[discord]` — rich presence.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiscordConfig {
    pub enabled: bool,
    pub client_id: String,
}

/// `[lastfm]` — scrobbling.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastfmConfig {
    pub enabled: bool,
    pub api_key: String,
    pub api_secret: String,
    pub username: String,
}

/// Resolve an XDG base dir: `$VAR` if it is set to an absolute path, else `$HOME/<fallback>`.
/// (The XDG spec says relative values must be ignored.)
pub fn xdg_dir(var_value: Option<std::ffi::OsString>, home: Option<PathBuf>, fallback: &str) -> PathBuf {
    if let Some(v) = var_value {
        let p = PathBuf::from(v);
        if p.is_absolute() {
            return p;
        }
    }
    home.unwrap_or_else(|| PathBuf::from("/tmp")).join(fallback)
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

/// `$XDG_CONFIG_HOME/amlite` (default `~/.config/amlite`). Not created automatically.
pub fn config_dir() -> PathBuf {
    xdg_dir(std::env::var_os("XDG_CONFIG_HOME"), home(), ".config").join("amlite")
}

/// `$XDG_DATA_HOME/amlite` (default `~/.local/share/amlite`). Not created automatically.
pub fn data_dir() -> PathBuf {
    xdg_dir(std::env::var_os("XDG_DATA_HOME"), home(), ".local/share").join("amlite")
}

/// Path of the config file: `config_dir()/config.toml`.
pub fn config_path() -> PathBuf {
    config_dir().join("config.toml")
}

/// Write `contents` to `path` atomically (temp file + rename), creating parent dirs.
pub(crate) fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)
}

impl Config {
    /// Load `config_dir()/config.toml`. Missing file → defaults, and the commented
    /// template is written. Parse errors are reported on stderr and yield defaults
    /// (the broken file is left untouched).
    pub fn load() -> Config {
        Self::load_from(&config_path())
    }

    /// Like [`Config::load`] but for an explicit path.
    pub fn load_from(path: &Path) -> Config {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).unwrap_or_else(|e| {
                eprintln!("amlite: {}: {e}; using defaults", path.display());
                Config::default()
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if let Err(e) = write_atomic(path, DEFAULT_CONFIG_TOML.as_bytes()) {
                    eprintln!("amlite: could not write default config {}: {e}", path.display());
                }
                Config::default()
            }
            Err(e) => {
                eprintln!("amlite: cannot read {}: {e}; using defaults", path.display());
                Config::default()
            }
        }
    }

    /// Parse TOML text (partial files are fine).
    pub fn parse(text: &str) -> Result<Config, toml::de::Error> {
        toml::from_str(text)
    }

    /// Serialize to TOML (comments from the template are not preserved).
    pub fn to_toml(&self) -> String {
        let body = toml::to_string_pretty(self).unwrap_or_default();
        format!("# amlite configuration (written by amlite)\n\n{body}")
    }

    /// Save to `config_dir()/config.toml`.
    pub fn save(&self) -> io::Result<()> {
        self.save_to(&config_path())
    }

    /// Save to an explicit path (atomic write).
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        write_atomic(path, self.to_toml().as_bytes())
    }

    /// The storefront override, if set.
    pub fn storefront(&self) -> Option<&str> {
        let s = self.apple.storefront.trim();
        (!s.is_empty()).then_some(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("amlite-cfg-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn template_parses_to_defaults() {
        assert_eq!(Config::parse(DEFAULT_CONFIG_TOML).unwrap(), Config::default());
    }

    #[test]
    fn defaults() {
        let c = Config::default();
        assert_eq!(c.apple.origin, "https://amlite.app/");
        assert_eq!(c.engine.python, "python3");
        assert_eq!(c.playback.autoplay, Autoplay::Mix);
        assert_eq!(c.playback.quality, Quality::High);
        assert!(!c.discord.enabled && !c.lastfm.enabled);
        assert_eq!(c.storefront(), None);
    }

    #[test]
    fn partial_file() {
        let c = Config::parse("[lastfm]\nenabled = true\napi_key = \"k\"\n[playback]\nautoplay = \"apple\"\n")
            .unwrap();
        assert!(c.lastfm.enabled);
        assert_eq!(c.lastfm.api_key, "k");
        assert_eq!(c.lastfm.api_secret, "");
        assert_eq!(c.playback.autoplay, Autoplay::Apple);
        assert_eq!(c.apple.origin, "https://amlite.app/");
        assert_eq!(Config::parse("").unwrap(), Config::default());
    }

    #[test]
    fn autoplay_values() {
        for (s, a) in [("off", Autoplay::Off), ("APPLE", Autoplay::Apple), ("mix", Autoplay::Mix), ("bogus", Autoplay::Mix)] {
            let c = Config::parse(&format!("[playback]\nautoplay = \"{s}\"")).unwrap();
            assert_eq!(c.playback.autoplay, a, "{s}");
        }
    }

    #[test]
    fn quality_values() {
        for (s, q) in [
            ("high", Quality::High),
            ("STANDARD", Quality::Standard),
            (" standard ", Quality::Standard),
            ("lossless", Quality::High),
            ("", Quality::High),
        ] {
            let c = Config::parse(&format!("[playback]\nquality = \"{s}\"")).unwrap();
            assert_eq!(c.playback.quality, q, "{s:?}");
        }
        assert_eq!(Config::parse("[playback]\nautoplay = \"off\"").unwrap().playback.quality, Quality::High);
    }

    #[test]
    fn crossfade_values() {
        assert_eq!(Config::parse("").unwrap().playback.crossfade_secs(), DEFAULT_CROSSFADE);
        assert_eq!(Config::parse("[playback]\ncrossfade = 0.0").unwrap().playback.crossfade_secs(), 0.0);
        assert_eq!(Config::parse("[playback]\ncrossfade = 3.5").unwrap().playback.crossfade_secs(), 3.5);
        assert_eq!(Config::parse("[playback]\ncrossfade = 40.0").unwrap().playback.crossfade_secs(), MAX_CROSSFADE);
        assert_eq!(Config::parse("[playback]\ncrossfade = -2.0").unwrap().playback.crossfade_secs(), 0.0);
    }

    #[test]
    fn unknown_keys_ignored() {
        let c = Config::parse("[apple]\nstorefront = \"in\"\nfuture_key = 1\n[newsection]\nx=1").unwrap();
        assert_eq!(c.storefront(), Some("in"));
    }

    #[test]
    fn first_run_writes_template_and_roundtrip() {
        let dir = scratch("rt");
        let path = dir.join("sub/config.toml");
        let c = Config::load_from(&path);
        assert_eq!(c, Config::default());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DEFAULT_CONFIG_TOML);

        let mut c2 = c.clone();
        c2.discord.enabled = true;
        c2.discord.client_id = "123".into();
        c2.playback.autoplay = Autoplay::Off;
        c2.playback.quality = Quality::Standard;
        c2.save_to(&path).unwrap();
        assert_eq!(Config::load_from(&path), c2);
        assert!(std::fs::read_to_string(&path).unwrap().contains("quality = \"standard\""));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_file_not_overwritten() {
        let dir = scratch("broken");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "[apple\nbroken").unwrap();
        assert_eq!(Config::load_from(&path), Config::default());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[apple\nbroken");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn xdg_resolution() {
        let home = Some(PathBuf::from("/home/u"));
        assert_eq!(xdg_dir(Some("/x/cfg".into()), home.clone(), ".config"), PathBuf::from("/x/cfg"));
        assert_eq!(xdg_dir(Some("relative".into()), home.clone(), ".config"), PathBuf::from("/home/u/.config"));
        assert_eq!(xdg_dir(Some("".into()), home.clone(), ".config"), PathBuf::from("/home/u/.config"));
        assert_eq!(xdg_dir(None, home, ".local/share"), PathBuf::from("/home/u/.local/share"));
        assert!(config_dir().ends_with("amlite") && data_dir().ends_with("amlite"));
    }
}
