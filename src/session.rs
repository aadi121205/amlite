//! Last playback session (`data_dir()/last-session.json`), restored on startup.
//!
//! Written atomically (temp file + rename) with mode `0600`. [`Session::load`]
//! returns `None` for a missing/corrupt file, an empty queue, or a session older
//! than [`MAX_AGE_SECS`]. The queue is capped at [`MAX_IDS`] ids, keeping a
//! window around the current index.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// File name inside `data_dir()`.
pub const FILE_NAME: &str = "last-session.json";
/// Maximum number of queue ids persisted.
pub const MAX_IDS: usize = 300;
/// How many ids before the current index are kept when capping.
const KEEP_BEFORE: usize = 50;
/// Sessions older than this are discarded on load (30 days).
pub const MAX_AGE_SECS: u64 = 30 * 24 * 60 * 60;

/// A resumable playback session.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Session {
    /// What the queue came from: `"songs"`, `"album"`, `"playlist"` or `"station"`.
    pub kind: String,
    /// Queue item ids (for `album`/`playlist`/`station` usually the container id
    /// first or the track ids, as the caller chooses).
    pub ids: Vec<String>,
    /// Index of the current item in `ids`.
    pub index: usize,
    /// Playback position within the current track, in seconds.
    pub position: f64,
    /// Id of the track that was playing.
    pub track_id: String,
    /// When the session was saved (Unix seconds). Stamped by `save`/`save_to`.
    pub saved_unix: u64,
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Default path: `data_dir()/last-session.json`.
pub fn default_path() -> PathBuf {
    crate::config::data_dir().join(FILE_NAME)
}

impl Session {
    /// Load the last session, if it exists, parses, is non-empty and fresh.
    pub fn load() -> Option<Session> {
        Self::load_from(&default_path())
    }

    /// Like [`Session::load`] for an explicit path.
    pub fn load_from(path: &Path) -> Option<Session> {
        Self::load_from_at(path, now_unix())
    }

    /// Like [`Session::load_from`] with an explicit "now" (Unix seconds).
    pub fn load_from_at(path: &Path, now: u64) -> Option<Session> {
        let bytes = std::fs::read(path).ok()?;
        let s: Session = serde_json::from_slice(&bytes).ok()?;
        if s.ids.is_empty() || now.saturating_sub(s.saved_unix) > MAX_AGE_SECS {
            return None;
        }
        Some(s.normalized())
    }

    /// Save to `data_dir()/last-session.json` (stamps `saved_unix` with now).
    pub fn save(&self) -> io::Result<()> {
        self.save_to(&default_path())
    }

    /// Save to an explicit path: atomic, mode 0600, ids capped to [`MAX_IDS`],
    /// `saved_unix` set to the current time.
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        let mut s = self.normalized();
        s.saved_unix = now_unix();
        write_private_atomic(path, &serde_json::to_vec(&s)?)
    }

    /// Delete the saved session (missing file is not an error).
    pub fn clear() -> io::Result<()> {
        Self::clear_at(&default_path())
    }

    /// Delete the session file at `path` (missing file is not an error).
    pub fn clear_at(path: &Path) -> io::Result<()> {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Copy with ids capped to [`MAX_IDS`] (window around `index`, index
    /// adjusted), index clamped into range and a finite, non-negative position.
    pub fn normalized(&self) -> Session {
        let mut s = self.clone();
        if s.ids.len() > MAX_IDS {
            let index = s.index.min(s.ids.len() - 1);
            let start = index.saturating_sub(KEEP_BEFORE).min(s.ids.len() - MAX_IDS);
            s.ids = s.ids[start..start + MAX_IDS].to_vec();
            s.index = index - start;
        }
        if s.index >= s.ids.len() {
            s.index = 0;
        }
        if !s.position.is_finite() || s.position < 0.0 {
            s.position = 0.0;
        }
        s
    }

    /// Id at `index`, if any.
    pub fn current_id(&self) -> Option<&str> {
        self.ids.get(self.index).map(String::as_str)
    }
}

/// Write `contents` to `path` via a 0600 temp file + rename, creating parent dirs.
fn write_private_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp{}", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let result = (|| {
        let mut f = opts.open(&tmp)?;
        #[cfg(unix)]
        {
            // `mode` only applies on creation; fix up a stale temp file.
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        f.write_all(contents)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_path(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("amlite-session-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (dir.join("sub").join(FILE_NAME), dir)
    }

    fn sample() -> Session {
        Session {
            kind: "album".into(),
            ids: vec!["a".into(), "b".into(), "c".into()],
            index: 1,
            position: 42.5,
            track_id: "b".into(),
            saved_unix: 0,
        }
    }

    #[test]
    fn roundtrip_and_permissions() {
        let (path, dir) = tmp_path("rt");
        assert_eq!(Session::load_from(&path), None);
        let s = sample();
        s.save_to(&path).unwrap();
        let back = Session::load_from(&path).unwrap();
        assert!(back.saved_unix > 0 && now_unix() - back.saved_unix < 5);
        assert_eq!(Session { saved_unix: 0, ..back.clone() }, s);
        assert_eq!(back.current_id(), Some("b"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // No temp files left behind.
        assert_eq!(std::fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        Session::clear_at(&path).unwrap();
        assert!(!path.exists());
        Session::clear_at(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_empty_and_stale_are_none() {
        let (path, dir) = tmp_path("bad");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(Session::load_from(&path), None);
        std::fs::write(&path, "").unwrap();
        assert_eq!(Session::load_from(&path), None);

        Session { ids: vec![], ..sample() }.save_to(&path).unwrap();
        assert_eq!(Session::load_from(&path), None);

        let now = 2_000_000_000;
        let s = Session { saved_unix: now - MAX_AGE_SECS - 1, ..sample() };
        std::fs::write(&path, serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(Session::load_from_at(&path, now), None);
        let s = Session { saved_unix: now - MAX_AGE_SECS + 60, ..sample() };
        std::fs::write(&path, serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(Session::load_from_at(&path, now), Some(s));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_fields_default() {
        let (path, dir) = tmp_path("partial");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!(r#"{{"ids":["x"],"saved_unix":{}}}"#, now_unix())).unwrap();
        let s = Session::load_from(&path).unwrap();
        assert_eq!(s.ids, vec!["x".to_string()]);
        assert_eq!(s.index, 0);
        assert_eq!(s.kind, "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn many(n: usize, index: usize) -> Session {
        Session { kind: "songs".into(), ids: (0..n).map(|i| i.to_string()).collect(), index, ..Default::default() }
    }

    #[test]
    fn cap_keeps_window_around_index() {
        let s = many(1000, 500).normalized();
        assert_eq!(s.ids.len(), MAX_IDS);
        assert_eq!(s.current_id(), Some("500"));
        assert_eq!(s.index, KEEP_BEFORE);

        let s = many(1000, 10).normalized();
        assert_eq!((s.ids.len(), s.index, s.ids[0].as_str()), (MAX_IDS, 10, "0"));

        let s = many(1000, 990).normalized();
        assert_eq!(s.ids.len(), MAX_IDS);
        assert_eq!(s.ids.last().map(String::as_str), Some("999"));
        assert_eq!(s.current_id(), Some("990"));

        let s = many(300, 299).normalized();
        assert_eq!((s.ids.len(), s.index), (300, 299));
    }

    #[test]
    fn normalize_fixes_bad_values() {
        let s = Session { index: 10, position: f64::NAN, ..sample() }.normalized();
        assert_eq!((s.index, s.position), (0, 0.0));
        let s = Session { position: -3.0, ..sample() }.normalized();
        assert_eq!(s.position, 0.0);
        // Out-of-range index with an over-long queue.
        let s = many(500, 9999).normalized();
        assert_eq!(s.ids.len(), MAX_IDS);
        assert_eq!(s.current_id(), Some("499"));
    }

    #[test]
    fn save_caps_ids() {
        let (path, dir) = tmp_path("cap");
        many(1000, 700).save_to(&path).unwrap();
        let s = Session::load_from(&path).unwrap();
        assert_eq!(s.ids.len(), MAX_IDS);
        assert_eq!(s.current_id(), Some("700"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
