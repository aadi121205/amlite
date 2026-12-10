//! Last.fm scrobbling (blocking, ureq).
//!
//! Flow: [`LastFm::new`] loads a cached session key from `data_dir()/lastfm-session`;
//! if [`LastFm::is_authenticated`] is false, ask the user for their password once and
//! call [`LastFm::authenticate`] (auth.getMobileSession). Then call
//! [`LastFm::now_playing`] when a track starts and [`LastFm::scrobble`] when it ends if
//! [`should_scrobble`] says so. Call these off the GTK main thread (they block).

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use md5::{Digest, Md5};
use serde_json::Value;

use crate::config::LastfmConfig;
use crate::model::TrackInfo;

/// Last.fm API endpoint.
pub const API_URL: &str = "https://ws.audioscrobbler.com/2.0/";

/// Last.fm scrobble rule: the track is longer than 30 s and was played for at least
/// half its duration or 4 minutes, whichever comes first.
pub fn should_scrobble(duration_s: f64, played_s: f64) -> bool {
    duration_s > 30.0 && played_s >= (duration_s / 2.0).min(240.0)
}

/// Compute `api_sig`: params sorted by name, concatenated as `name+value` (UTF-8),
/// `format` and `callback` excluded, secret appended, MD5 → lowercase hex.
pub fn api_sig(params: &[(&str, &str)], secret: &str) -> String {
    let mut p: Vec<&(&str, &str)> = params.iter().filter(|(k, _)| *k != "format" && *k != "callback").collect();
    p.sort_by(|a, b| a.0.cmp(b.0));
    let mut h = Md5::new();
    for (k, v) in p {
        h.update(k.as_bytes());
        h.update(v.as_bytes());
    }
    h.update(secret.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Add `api_key`, `api_sig` and `format=json` to a method's params.
pub fn signed_params(mut params: Vec<(String, String)>, api_key: &str, secret: &str) -> Vec<(String, String)> {
    params.push(("api_key".into(), api_key.into()));
    let refs: Vec<(&str, &str)> = params.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let sig = api_sig(&refs, secret);
    params.push(("api_sig".into(), sig));
    params.push(("format".into(), "json".into()));
    params
}

/// Params (unsigned) for `track.updateNowPlaying`.
pub fn now_playing_params(t: &TrackInfo, sk: &str) -> Vec<(String, String)> {
    let mut p = vec![
        ("method".into(), "track.updateNowPlaying".into()),
        ("artist".into(), t.artist.clone()),
        ("track".into(), t.name.clone()),
        ("sk".into(), sk.into()),
    ];
    push_optional(&mut p, t);
    p
}

/// Params (unsigned) for `track.scrobble`.
pub fn scrobble_params(t: &TrackInfo, started_unix: i64, sk: &str) -> Vec<(String, String)> {
    let mut p = vec![
        ("method".into(), "track.scrobble".into()),
        ("artist".into(), t.artist.clone()),
        ("track".into(), t.name.clone()),
        ("timestamp".into(), started_unix.to_string()),
        ("sk".into(), sk.into()),
    ];
    push_optional(&mut p, t);
    p
}

fn push_optional(p: &mut Vec<(String, String)>, t: &TrackInfo) {
    if !t.album.is_empty() {
        p.push(("album".into(), t.album.clone()));
    }
    if t.duration_ms > 0 {
        p.push(("duration".into(), (t.duration_ms / 1000).to_string()));
    }
}

/// Last.fm errors.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// `api_key` / `api_secret` / `username` missing in config.
    NotConfigured,
    /// No session key; call [`LastFm::authenticate`].
    NotAuthenticated,
    /// Network/HTTP/parse failure.
    Http(String),
    /// Last.fm API error (`code` per Last.fm docs; 9 = invalid session, 4 = bad credentials).
    Api { code: i64, message: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NotConfigured => write!(f, "Last.fm API key, secret or username not configured"),
            Error::NotAuthenticated => write!(f, "not logged in to Last.fm"),
            Error::Http(e) => write!(f, "Last.fm request failed: {e}"),
            Error::Api { code, message } => write!(f, "Last.fm error {code}: {message}"),
        }
    }
}

impl std::error::Error for Error {}

/// Parse a Last.fm JSON response, mapping `{"error":N,"message":..}` to [`Error::Api`].
pub fn parse_response(body: &str) -> Result<Value, Error> {
    let v: Value = serde_json::from_str(body).map_err(|e| Error::Http(format!("bad JSON: {e}")))?;
    if let Some(code) = v.get("error").and_then(Value::as_i64) {
        let message = v.get("message").and_then(Value::as_str).unwrap_or_default().to_string();
        return Err(Error::Api { code, message });
    }
    Ok(v)
}

/// Last.fm client.
#[derive(Debug)]
pub struct LastFm {
    cfg: LastfmConfig,
    session_key: Option<String>,
    session_path: PathBuf,
    agent: ureq::Agent,
}

impl LastFm {
    /// Create a client; loads a cached session key from `data_dir()/lastfm-session`.
    pub fn new(cfg: &LastfmConfig) -> LastFm {
        Self::with_session_path(cfg, crate::config::data_dir().join("lastfm-session"))
    }

    /// Like [`LastFm::new`] with an explicit session-cache path.
    pub fn with_session_path(cfg: &LastfmConfig, session_path: PathBuf) -> LastFm {
        let session_key = read_session(&session_path, &cfg.username);
        LastFm {
            cfg: cfg.clone(),
            session_key,
            session_path,
            agent: ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(15)))
                .http_status_as_error(false)
                .build()
                .into(),
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.cfg.api_key.is_empty() && !self.cfg.api_secret.is_empty() && !self.cfg.username.is_empty()
    }

    pub fn is_authenticated(&self) -> bool {
        self.session_key.is_some()
    }

    /// Forget the session (deletes the cache file).
    pub fn logout(&mut self) {
        self.session_key = None;
        let _ = std::fs::remove_file(&self.session_path);
    }

    fn post(&self, params: Vec<(String, String)>) -> Result<Value, Error> {
        let params = signed_params(params, &self.cfg.api_key, &self.cfg.api_secret);
        let form: Vec<(&str, &str)> = params.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let mut resp = self
            .agent
            .post(API_URL)
            .header("User-Agent", "amlite")
            .send_form(form)
            .map_err(|e| Error::Http(e.to_string()))?;
        let body = resp.body_mut().read_to_string().map_err(|e| Error::Http(e.to_string()))?;
        parse_response(&body)
    }

    fn call_with_session(&mut self, params: impl FnOnce(&str) -> Vec<(String, String)>) -> Result<(), Error> {
        if !self.is_configured() {
            return Err(Error::NotConfigured);
        }
        let sk = self.session_key.clone().ok_or(Error::NotAuthenticated)?;
        match self.post(params(&sk)) {
            Err(Error::Api { code: 9, message }) => {
                self.logout();
                Err(Error::Api { code: 9, message })
            }
            r => r.map(|_| ()),
        }
    }

    /// `auth.getMobileSession` with the configured username and `password`; caches the
    /// session key (file mode 0600). The password is not stored.
    pub fn authenticate(&mut self, password: &str) -> Result<(), Error> {
        if !self.is_configured() {
            return Err(Error::NotConfigured);
        }
        let v = self.post(vec![
            ("method".into(), "auth.getMobileSession".into()),
            ("username".into(), self.cfg.username.clone()),
            ("password".into(), password.into()),
        ])?;
        let key = v
            .pointer("/session/key")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::Http("no session key in response".into()))?
            .to_string();
        write_session(&self.session_path, &self.cfg.username, &key).map_err(|e| Error::Http(e.to_string()))?;
        self.session_key = Some(key);
        Ok(())
    }

    /// `track.updateNowPlaying`.
    pub fn now_playing(&mut self, t: &TrackInfo) -> Result<(), Error> {
        let t = t.clone();
        self.call_with_session(move |sk| now_playing_params(&t, sk))
    }

    /// `track.scrobble`; `started_unix` = when playback of the track started.
    /// Check [`should_scrobble`] before calling.
    pub fn scrobble(&mut self, t: &TrackInfo, started_unix: i64) -> Result<(), Error> {
        let t = t.clone();
        self.call_with_session(move |sk| scrobble_params(&t, started_unix, sk))
    }
}

fn read_session(path: &Path, username: &str) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    let name = v.get("name").and_then(Value::as_str).unwrap_or_default();
    if !username.is_empty() && !name.eq_ignore_ascii_case(username) {
        return None;
    }
    v.get("key").and_then(Value::as_str).filter(|k| !k.is_empty()).map(String::from)
}

fn write_session(path: &Path, username: &str, key: &str) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    f.write_all(serde_json::json!({"name": username, "key": key}).to_string().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrobble_rule() {
        assert!(!should_scrobble(30.0, 30.0), "30 s tracks never scrobble");
        assert!(should_scrobble(31.0, 15.5));
        assert!(!should_scrobble(31.0, 15.4));
        assert!(should_scrobble(200.0, 100.0));
        assert!(!should_scrobble(200.0, 99.9));
        assert!(should_scrobble(600.0, 240.0), "4 minutes is enough for long tracks");
        assert!(!should_scrobble(600.0, 239.0));
        assert!(!should_scrobble(0.0, 1000.0));
    }

    #[test]
    fn signature_known_vectors() {
        // Expected values computed independently with:
        // printf '%s' 'api_keyKEYartistÄrtist & Comethodtrack.scrobbleskSKtimestamp1700000000trackTSECRET' | md5sum
        let p = [
            ("track", "T"),
            ("method", "track.scrobble"),
            ("format", "json"),
            ("artist", "Ärtist & Co"),
            ("sk", "SK"),
            ("timestamp", "1700000000"),
            ("api_key", "KEY"),
            ("callback", "cb"),
        ];
        assert_eq!(api_sig(&p, "SECRET"), "25ab97d9572f66d282133e712f136046");
        // printf '%s' 'api_keyxxmethodauth.getMobileSessionpasswordp@ss wordusernamebobyy' | md5sum
        let p = [("username", "bob"), ("password", "p@ss word"), ("method", "auth.getMobileSession"), ("api_key", "xx")];
        assert_eq!(api_sig(&p, "yy"), "513ed0b734888c9bac73aa74b852fed6");
    }

    #[test]
    fn signed_param_set() {
        let t = TrackInfo {
            name: "T".into(),
            artist: "Ärtist & Co".into(),
            duration_ms: 0,
            ..Default::default()
        };
        let p = signed_params(scrobble_params(&t, 1_700_000_000, "SK"), "KEY", "SECRET");
        let get = |k: &str| p.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str());
        assert_eq!(get("api_sig"), Some("25ab97d9572f66d282133e712f136046"));
        assert_eq!(get("format"), Some("json"));
        assert_eq!(get("album"), None, "empty album omitted");

        let t2 = TrackInfo { album: "Al".into(), duration_ms: 123_900, ..t };
        let p = now_playing_params(&t2, "SK");
        assert!(p.contains(&("album".into(), "Al".into())));
        assert!(p.contains(&("duration".into(), "123".into())));
        assert!(p.contains(&("method".into(), "track.updateNowPlaying".into())));
    }

    #[test]
    fn response_parsing() {
        assert_eq!(
            parse_response(r#"{"error":9,"message":"Invalid session key"}"#),
            Err(Error::Api { code: 9, message: "Invalid session key".into() })
        );
        assert!(parse_response(r#"{"session":{"name":"bob","key":"abc"}}"#).is_ok());
        assert!(matches!(parse_response("<html>"), Err(Error::Http(_))));
    }

    #[test]
    fn session_cache_and_guards() {
        let dir = std::env::temp_dir().join(format!("amlite-lastfm-{}", std::process::id()));
        let path = dir.join("lastfm-session");
        let cfg = LastfmConfig { enabled: true, api_key: "k".into(), api_secret: "s".into(), username: "Bob".into() };
        let mut lf = LastFm::with_session_path(&cfg, path.clone());
        assert!(lf.is_configured() && !lf.is_authenticated());
        assert_eq!(lf.now_playing(&TrackInfo::default()), Err(Error::NotAuthenticated));

        write_session(&path, "bob", "SESSION").unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let mut lf = LastFm::with_session_path(&cfg, path.clone());
        assert!(lf.is_authenticated());
        // Cache for a different user is ignored.
        let other = LastfmConfig { username: "alice".into(), ..cfg.clone() };
        assert!(!LastFm::with_session_path(&other, path.clone()).is_authenticated());
        lf.logout();
        assert!(!lf.is_authenticated() && !path.exists());

        let mut unconfigured = LastFm::with_session_path(&LastfmConfig::default(), path);
        assert_eq!(unconfigured.authenticate("pw"), Err(Error::NotConfigured));
        assert_eq!(unconfigured.scrobble(&TrackInfo::default(), 0), Err(Error::NotConfigured));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
