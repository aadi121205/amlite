//! Recent search terms (`data_dir()/search-history.json`), newest first.
//!
//! At most [`MAX_TERMS`] terms; duplicates are detected case-insensitively
//! (re-adding a term moves it to the front with the newest spelling). Terms are
//! trimmed and ones shorter than [`MIN_LEN`] characters are ignored.

use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// File name inside `data_dir()`.
pub const FILE_NAME: &str = "search-history.json";
/// Maximum number of remembered terms.
pub const MAX_TERMS: usize = 15;
/// Minimum term length (in characters, after trimming).
pub const MIN_LEN: usize = 2;

/// Recent search terms, newest first. Stored on disk as a JSON array of strings.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SearchHistory {
    pub terms: Vec<String>,
}

/// Default path: `data_dir()/search-history.json`.
pub fn default_path() -> PathBuf {
    crate::config::data_dir().join(FILE_NAME)
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

impl SearchHistory {
    /// Load from `data_dir()/search-history.json` (empty if missing or corrupt).
    pub fn load() -> SearchHistory {
        Self::load_from(&default_path())
    }

    /// Load from an explicit path (empty if missing or corrupt). Entries are
    /// re-sanitised (trimmed, deduped, capped).
    pub fn load_from(path: &Path) -> SearchHistory {
        let raw: Vec<String> =
            std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let mut h = SearchHistory::default();
        // Oldest first so the newest end up at the front.
        for t in raw.iter().rev() {
            h.add(t);
        }
        h
    }

    /// Save to `data_dir()/search-history.json`.
    pub fn save(&self) -> io::Result<()> {
        self.save_to(&default_path())
    }

    /// Save to an explicit path (atomic write, compact JSON array).
    pub fn save_to(&self, path: &Path) -> io::Result<()> {
        crate::config::write_atomic(path, &serde_json::to_vec(&self.terms)?)
    }

    /// Record a search. Returns `false` if the term was ignored (too short).
    pub fn add(&mut self, term: &str) -> bool {
        let term = term.trim();
        if term.chars().count() < MIN_LEN {
            return false;
        }
        self.terms.retain(|t| !same(t, term));
        self.terms.insert(0, term.to_string());
        self.terms.truncate(MAX_TERMS);
        true
    }

    /// Remove a term (case-insensitive, trimmed). Returns whether anything was removed.
    pub fn remove(&mut self, term: &str) -> bool {
        let term = term.trim();
        let before = self.terms.len();
        self.terms.retain(|t| !same(t, term));
        self.terms.len() != before
    }

    /// Forget all terms.
    pub fn clear(&mut self) {
        self.terms.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    pub fn len(&self) -> usize {
        self.terms.len()
    }

    /// Terms matching `query` case-insensitively: those starting with it first,
    /// then those containing it elsewhere, each group newest first. An empty
    /// (or whitespace) query returns all terms.
    pub fn matching(&self, query: &str) -> Vec<&str> {
        let q = query.trim().to_lowercase();
        let (mut prefix, mut contains) = (Vec::new(), Vec::new());
        for t in &self.terms {
            let lower = t.to_lowercase();
            if lower.starts_with(&q) {
                prefix.push(t.as_str());
            } else if lower.contains(&q) {
                contains.push(t.as_str());
            }
        }
        prefix.extend(contains);
        prefix
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_orders_dedupes_and_trims() {
        let mut h = SearchHistory::default();
        assert!(h.add("  Taylor Swift "));
        assert!(h.add("radiohead"));
        assert!(!h.add(" a "));
        assert!(!h.add(""));
        assert!(h.add("éé"));
        assert!(h.add("TAYLOR swift"));
        assert_eq!(h.terms, vec!["TAYLOR swift", "éé", "radiohead"]);
    }

    #[test]
    fn cap_at_max() {
        let mut h = SearchHistory::default();
        for i in 0..40 {
            h.add(&format!("term {i}"));
        }
        assert_eq!(h.len(), MAX_TERMS);
        assert_eq!(h.terms[0], "term 39");
        assert_eq!(h.terms[MAX_TERMS - 1], format!("term {}", 40 - MAX_TERMS));
    }

    #[test]
    fn remove_and_clear() {
        let mut h = SearchHistory::default();
        h.add("Beatles");
        h.add("Bach");
        assert!(h.remove(" beatles"));
        assert!(!h.remove("beatles"));
        assert_eq!(h.terms, vec!["Bach"]);
        h.clear();
        assert!(h.is_empty());
    }

    #[test]
    fn matching_prefix_first() {
        let mut h = SearchHistory::default();
        for t in ["the beatles", "Beach House", "abba", "Beatles remastered", "Bee Gees"] {
            h.add(t);
        }
        assert_eq!(h.matching("bea"), vec!["Beatles remastered", "Beach House", "the beatles"]);
        assert_eq!(h.matching("BEE"), vec!["Bee Gees"]);
        assert_eq!(h.matching("zzz"), Vec::<&str>::new());
        assert_eq!(h.matching("  ").len(), 5);
    }

    #[test]
    fn save_load_roundtrip_and_corrupt() {
        let dir = std::env::temp_dir().join(format!("amlite-search-{}", std::process::id()));
        let path = dir.join(FILE_NAME);
        assert!(SearchHistory::load_from(&path).is_empty());
        let mut h = SearchHistory::default();
        h.add("one more");
        h.add("two");
        h.save_to(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"["two","one more"]"#);
        assert_eq!(SearchHistory::load_from(&path), h);

        // Hand-edited file gets sanitised: trimmed, deduped (newest wins), short dropped.
        std::fs::write(&path, r#"[" Foo ","x","FOO","bar"]"#).unwrap();
        assert_eq!(SearchHistory::load_from(&path).terms, vec!["Foo", "bar"]);

        std::fs::write(&path, "{garbage").unwrap();
        assert!(SearchHistory::load_from(&path).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
