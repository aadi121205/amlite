//! Lyrics: Apple TTML and LRC parsing, LRCLIB fetching, and time lookup.
//!
//! - [`parse_ttml`]: Apple Music TTML, line-timed (`<p begin end>`) or word/syllable-timed
//!   (`<span begin end>` inside `<p>`), with `<div>` song sections, XML entities, and
//!   background vocals (`ttm:role="x-bg"` spans) split out into [`Line::background`].
//! - [`parse_lrc`]: LRC with multiple timestamps per line, `[offset:±ms]`, metadata tags,
//!   and enhanced word timings (`<mm:ss.xx>`). Text without timestamps is returned
//!   unsynced.
//! - [`fetch_lrclib`]: blocking lookup on lrclib.net (`/api/get`, then `/api/search`).
//! - [`Lyrics::line_at`]: binary search for the line at a playback position.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A timed word or syllable. `text` keeps its trailing space if the source had one,
/// so concatenating `words` reproduces the line text.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// One lyric line. For unsynced lyrics, `start_ms == end_ms == 0`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    /// Word/syllable timings, if the source had them (may be empty).
    #[serde(default)]
    pub words: Vec<Word>,
    /// Background vocals (TTML `x-bg` spans), if any.
    #[serde(default)]
    pub background: Option<String>,
    /// TTML `ttm:agent` (e.g. `v1`, `v2` for duets), if any.
    #[serde(default)]
    pub agent: Option<String>,
}

/// Parsed lyrics.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Lyrics {
    pub synced: bool,
    pub lines: Vec<Line>,
}

/// While past a line's end, keep reporting it for up to this long before
/// [`Lyrics::line_at`] returns `None` (avoids flicker in short gaps).
pub const LINE_GRACE_MS: u64 = 2000;

impl Lyrics {
    /// Index of the line being sung at `ms`: the last line with `start_ms <= ms`,
    /// unless `ms` is more than [`LINE_GRACE_MS`] past its end (instrumental gap).
    /// Always `None` for unsynced lyrics or before the first line.
    pub fn line_at(&self, ms: u64) -> Option<usize> {
        let i = self.line_at_or_before(ms)?;
        let l = &self.lines[i];
        (ms < l.end_ms.max(l.start_ms).saturating_add(LINE_GRACE_MS)).then_some(i)
    }

    /// Index of the last line with `start_ms <= ms` (no gap handling). `None` if unsynced.
    pub fn line_at_or_before(&self, ms: u64) -> Option<usize> {
        if !self.synced || self.lines.is_empty() {
            return None;
        }
        let n = self.lines.partition_point(|l| l.start_ms <= ms);
        n.checked_sub(1)
    }

    /// Text of the line at `ms` (see [`Lyrics::line_at`]); empty lines yield `None`.
    pub fn text_at(&self, ms: u64) -> Option<&str> {
        self.line_at(ms).map(|i| self.lines[i].text.as_str()).filter(|t| !t.trim().is_empty())
    }

    /// All text joined with newlines.
    pub fn plain_text(&self) -> String {
        self.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join("\n")
    }

    /// Synced lyrics as (enhanced) LRC: `[mm:ss.xx]` per line and, when word timings are
    /// known, `<mm:ss.xx>` before every word plus a closing tag where a word ends before the
    /// next one starts. Unsynced lyrics come back as plain text. [`parse_lrc`] reads it back.
    pub fn to_lrc(&self) -> String {
        if !self.synced {
            return self.plain_text();
        }
        let mut out = String::new();
        for l in self.lines.iter().filter(|l| !l.text.trim().is_empty()) {
            out.push_str(&format!("[{}]", lrc_stamp(l.start_ms)));
            if l.words.is_empty() {
                out.push_str(l.text.trim());
            } else {
                for (k, w) in l.words.iter().enumerate() {
                    out.push_str(&format!("<{}>{}", lrc_stamp(w.start_ms), w.text));
                    let next = l.words.get(k + 1).map(|n| n.start_ms);
                    if w.end_ms > w.start_ms && next.is_none_or(|n| w.end_ms < n) {
                        out.push_str(&format!("<{}>", lrc_stamp(w.end_ms)));
                    }
                }
            }
            out.push('\n');
        }
        out.truncate(out.trim_end().len());
        out
    }

    pub fn is_empty(&self) -> bool {
        self.lines.iter().all(|l| l.text.trim().is_empty())
    }

    fn finish(mut self) -> Lyrics {
        if self.synced {
            self.lines.sort_by_key(|l| l.start_ms);
        }
        self
    }
}

/// Unsynced lyrics from plain text (one line per text line; blank lines kept as stanza breaks,
/// leading/trailing blank lines dropped).
pub fn parse_plain(text: &str) -> Lyrics {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let start = lines.iter().position(|l| !l.trim().is_empty()).unwrap_or(lines.len());
    let end = lines.iter().rposition(|l| !l.trim().is_empty()).map_or(start, |i| i + 1);
    Lyrics {
        synced: false,
        lines: lines[start..end].iter().map(|t| Line { text: t.trim().to_string(), ..Default::default() }).collect(),
    }
}

/// Parse a clock/offset time into milliseconds. Accepts `"1:02.345"`, `"62.345"`,
/// `"00:01:02.345"`, `"12.5s"`, `"250ms"`, `"1.5m"`, `"0.5h"`, `"01:02"`.
pub fn parse_time(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let num = |x: &str| -> Option<f64> {
        let v: f64 = x.parse().ok()?;
        (v.is_finite() && v >= 0.0).then_some(v)
    };
    let secs = if let Some(x) = s.strip_suffix("ms") {
        num(x)? / 1000.0
    } else if let Some(x) = s.strip_suffix('s') {
        num(x)?
    } else if let Some(x) = s.strip_suffix('m') {
        num(x)? * 60.0
    } else if let Some(x) = s.strip_suffix('h') {
        num(x)? * 3600.0
    } else {
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() > 3 {
            return None;
        }
        let mut total = 0.0;
        for (i, p) in parts.iter().enumerate() {
            let v = num(p)?;
            if i + 1 < parts.len() && p.contains('.') {
                return None;
            }
            total = total * 60.0 + v;
        }
        total
    };
    Some((secs * 1000.0).round() as u64)
}

// ---------------------------------------------------------------- minimal XML

#[derive(Debug, PartialEq)]
enum Xml<'a> {
    Start { name: &'a str, attrs: Vec<(&'a str, String)>, empty: bool },
    End { name: &'a str },
    Text(String),
}

/// Decode XML entities (`&amp;` `&lt;` `&gt;` `&quot;` `&apos;` `&#NN;` `&#xHH;`).
/// Unknown entities are kept verbatim.
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(semi) = rest[..rest.len().min(12)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let ent = &rest[1..semi];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// Tokenize XML into start/end/text events. Comments, PIs, DOCTYPE are skipped;
/// CDATA becomes text. Lenient: malformed tails end the stream.
fn xml_events(src: &str) -> Vec<Xml<'_>> {
    let mut out = Vec::new();
    let mut i = 0;
    let b = src.as_bytes();
    while i < b.len() {
        if b[i] != b'<' {
            let end = src[i..].find('<').map_or(b.len(), |j| i + j);
            out.push(Xml::Text(decode_entities(&src[i..end])));
            i = end;
            continue;
        }
        let rest = &src[i..];
        if let Some(r) = rest.strip_prefix("<!--") {
            i += 4 + r.find("-->").map_or(r.len(), |j| j + 3);
        } else if let Some(r) = rest.strip_prefix("<![CDATA[") {
            let j = r.find("]]>").unwrap_or(r.len());
            out.push(Xml::Text(r[..j].to_string()));
            i += 9 + (j + 3).min(r.len());
        } else if rest.starts_with("<?") || rest.starts_with("<!") {
            i += rest.find('>').map_or(rest.len(), |j| j + 1);
        } else {
            // Find the tag end, respecting quoted attribute values.
            let mut j = 1;
            let mut quote: Option<u8> = None;
            let rb = rest.as_bytes();
            while j < rb.len() {
                match (quote, rb[j]) {
                    (Some(q), c) if c == q => quote = None,
                    (None, b'"' | b'\'') => quote = Some(rb[j]),
                    (None, b'>') => break,
                    _ => {}
                }
                j += 1;
            }
            if j >= rb.len() {
                break;
            }
            let inner = &rest[1..j];
            i += j + 1;
            if let Some(name) = inner.strip_prefix('/') {
                out.push(Xml::End { name: name.trim() });
                continue;
            }
            let (inner, empty) = match inner.strip_suffix('/') {
                Some(x) => (x, true),
                None => (inner, false),
            };
            let name_end = inner.find(|c: char| c.is_whitespace()).unwrap_or(inner.len());
            let name = &inner[..name_end];
            let mut attrs = Vec::new();
            let mut a = inner[name_end..].trim_start();
            while let Some(eq) = a.find('=') {
                let key = a[..eq].trim();
                let v = a[eq + 1..].trim_start();
                let Some(q) = v.chars().next().filter(|c| *c == '"' || *c == '\'') else { break };
                let Some(close) = v[1..].find(q) else { break };
                attrs.push((key, decode_entities(&v[1..1 + close])));
                a = v[1 + close + 1..].trim_start();
            }
            out.push(Xml::Start { name, attrs, empty });
            if empty {
                out.push(Xml::End { name });
            }
        }
    }
    out
}

fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

fn attr<'a>(attrs: &'a [(&str, String)], key: &str) -> Option<&'a str> {
    attrs.iter().find(|(k, _)| local(k) == key).map(|(_, v)| v.as_str())
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Default)]
struct PBuilder {
    begin: Option<u64>,
    end: Option<u64>,
    agent: Option<String>,
    main: String,
    bg: String,
    words: Vec<Word>,
}

/// Parse Apple Music TTML. Line-timed and word-timed documents are both supported;
/// documents without timing (`itunes:timing="None"`) produce unsynced lyrics.
/// Returns empty (unsynced) lyrics on input with no `<p>` elements.
pub fn parse_ttml(src: &str) -> Lyrics {
    let events = xml_events(src);
    let mut lines = Vec::new();
    let mut cur: Option<PBuilder> = None;
    // Stack of open spans inside the current <p>: (is_background, begin, end).
    let mut spans: Vec<(bool, Option<u64>, Option<u64>)> = Vec::new();
    let mut in_head = 0usize;

    for ev in events {
        match ev {
            Xml::Start { name, attrs, .. } => match local(name) {
                "head" => in_head += 1,
                "p" if in_head == 0 => {
                    spans.clear();
                    cur = Some(PBuilder {
                        begin: attr(&attrs, "begin").and_then(parse_time),
                        end: attr(&attrs, "end").and_then(parse_time),
                        agent: attr(&attrs, "agent").map(String::from),
                        ..Default::default()
                    });
                }
                "span" if cur.is_some() => {
                    let parent_bg = spans.last().is_some_and(|s| s.0);
                    let bg = parent_bg || attr(&attrs, "role").is_some_and(|r| r == "x-bg");
                    spans.push((bg, attr(&attrs, "begin").and_then(parse_time), attr(&attrs, "end").and_then(parse_time)));
                }
                "br" => {
                    if let Some(p) = cur.as_mut() {
                        p.main.push(' ');
                    }
                }
                _ => {}
            },
            Xml::End { name } => match local(name) {
                "head" => in_head = in_head.saturating_sub(1),
                "span" => {
                    spans.pop();
                }
                "p" => {
                    if let Some(p) = cur.take() {
                        let text = collapse_ws(&p.main);
                        let bg = collapse_ws(&p.bg);
                        let bg = bg.trim_matches(|c| c == '(' || c == ')').trim().to_string();
                        let mut words = p.words;
                        // Normalize word texts: collapse inner whitespace, single trailing space.
                        for w in &mut words {
                            let trailing = w.text.ends_with(char::is_whitespace);
                            w.text = collapse_ws(&w.text);
                            if trailing {
                                w.text.push(' ');
                            }
                        }
                        words.retain(|w| !w.text.is_empty());
                        if let Some(last) = words.last_mut() {
                            last.text.truncate(last.text.trim_end().len());
                        }
                        let begin = p.begin.or_else(|| words.iter().map(|w| w.start_ms).min());
                        let end = p.end.or_else(|| words.iter().map(|w| w.end_ms).max());
                        if text.is_empty() && bg.is_empty() {
                            continue;
                        }
                        lines.push((
                            begin,
                            Line {
                                start_ms: begin.unwrap_or(0),
                                end_ms: end.or(begin).unwrap_or(0),
                                text,
                                words,
                                background: (!bg.is_empty()).then_some(bg),
                                agent: p.agent,
                            },
                        ));
                    }
                    spans.clear();
                }
                _ => {}
            },
            Xml::Text(t) => {
                let Some(p) = cur.as_mut() else { continue };
                match spans.last() {
                    Some(&(true, ..)) => p.bg.push_str(&t),
                    Some(&(false, b, e)) => {
                        p.main.push_str(&t);
                        if let (Some(b), Some(e)) = (b, e) {
                            p.words.push(Word { start_ms: b, end_ms: e, text: t });
                        }
                    }
                    None => {
                        p.main.push_str(&t);
                        // Whitespace between timed spans belongs to the previous word.
                        if t.chars().all(char::is_whitespace)
                            && let Some(w) = p.words.last_mut()
                        {
                            w.text.push(' ');
                        }
                    }
                }
            }
        }
    }
    let synced = !lines.is_empty() && lines.iter().all(|(b, _)| b.is_some());
    let mut ly = Lyrics { synced, lines: lines.into_iter().map(|(_, l)| l).collect() };
    if !synced {
        for l in &mut ly.lines {
            l.start_ms = 0;
            l.end_ms = 0;
            l.words.clear();
        }
    }
    ly.finish()
}

// ---------------------------------------------------------------- LRC

/// Enhanced-LRC word: (start ms, text).
type TimedChunk = (u64, String);

/// `mm:ss.xx` (centiseconds, rounded) for an LRC tag.
fn lrc_stamp(ms: u64) -> String {
    let cs = (ms + 5) / 10;
    format!("{:02}:{:02}.{:02}", cs / 6000, cs / 100 % 60, cs % 100)
}

/// Parse a `[mm:ss.xx]`-style tag body as a timestamp.
fn lrc_time(tag: &str) -> Option<u64> {
    let tag = tag.trim();
    if !tag.contains(':') || !tag.as_bytes().first()?.is_ascii_digit() {
        return None;
    }
    parse_time(tag)
}

/// Parse LRC. Supports multiple leading timestamps per line, `[offset:+/-ms]`
/// (positive = lyrics earlier), metadata tags (ignored), and enhanced-LRC word times.
/// If no line has a timestamp, the text is returned unsynced via [`parse_plain`].
pub fn parse_lrc(src: &str) -> Lyrics {
    let mut offset: i64 = 0;
    // (timestamp, line text, enhanced-LRC word starts)
    let mut timed: Vec<(u64, String, Vec<TimedChunk>)> = Vec::new();
    let mut untimed = String::new();

    for raw in src.lines() {
        let mut rest = raw.trim();
        let mut stamps = Vec::new();
        let mut is_meta = false;
        while let Some(r) = rest.strip_prefix('[') {
            let Some(close) = r.find(']') else { break };
            let tag = &r[..close];
            if let Some(t) = lrc_time(tag) {
                stamps.push(t);
            } else if let Some((k, v)) = tag.split_once(':') {
                is_meta = true;
                if k.trim().eq_ignore_ascii_case("offset") {
                    offset = v.trim().trim_start_matches('+').parse().unwrap_or(0);
                }
            } else {
                break;
            }
            rest = r[close + 1..].trim_start();
        }
        if stamps.is_empty() {
            if !is_meta {
                untimed.push_str(raw);
                untimed.push('\n');
            }
            continue;
        }
        // Enhanced LRC: <mm:ss.xx>word <mm:ss.xx>word
        let mut words = Vec::new();
        let mut text = String::new();
        let mut r = rest;
        while !r.is_empty() {
            if let Some(after) = r.strip_prefix('<')
                && let Some(close) = after.find('>')
                && let Some(t) = lrc_time(&after[..close])
            {
                words.push((t, String::new()));
                r = &after[close + 1..];
                continue;
            }
            let next = r.char_indices().skip(1).find(|&(_, c)| c == '<').map_or(r.len(), |(j, _)| j);
            let chunk = &r[..next];
            text.push_str(chunk);
            if let Some(w) = words.last_mut() {
                w.1.push_str(chunk);
            }
            r = &r[next..];
        }
        let text = collapse_ws(&text);
        for t in stamps {
            timed.push((t, text.clone(), words.clone()));
        }
    }

    if timed.is_empty() {
        return parse_plain(&untimed);
    }
    let shift = |t: u64| (t as i64 - offset).max(0) as u64;
    timed.sort_by_key(|(t, ..)| *t);
    let starts: Vec<u64> = timed.iter().map(|(t, ..)| shift(*t)).collect();
    let n = timed.len();
    let lines = timed
        .into_iter()
        .enumerate()
        .map(|(i, (_, text, ws))| {
            let start = starts[i];
            let end = if i + 1 < n { starts[i + 1] } else { start + 5000 };
            let mut words: Vec<Word> = Vec::new();
            for (k, (t, w)) in ws.iter().enumerate() {
                let wend = ws.get(k + 1).map_or(end, |x| shift(x.0));
                if !w.trim().is_empty() {
                    words.push(Word { start_ms: shift(*t), end_ms: wend, text: w.trim_start().to_string() });
                } else if let Some(prev) = words.last_mut() {
                    // A tag with no word after it closes the previous word (which already
                    // ends at this tag); whitespace after it still separates the words.
                    if !w.is_empty() && !prev.text.ends_with(char::is_whitespace) {
                        prev.text.push(' ');
                    }
                }
            }
            if let Some(last) = words.last_mut() {
                last.text.truncate(last.text.trim_end().len());
            }
            Line { start_ms: start, end_ms: end.max(start), text, words, ..Default::default() }
        })
        .collect();
    Lyrics { synced: true, lines }.finish()
}

// ---------------------------------------------------------------- LRCLIB

const LRCLIB: &str = "https://lrclib.net";
/// Generic User-Agent for LRCLIB (no personal information).
pub const USER_AGENT: &str = "amlite (https://github.com/)";

/// Build Lyrics from an LRCLIB record (`syncedLyrics` preferred, else `plainLyrics`).
/// Instrumental or empty records yield `None`.
pub fn from_lrclib_json(v: &Value) -> Option<Lyrics> {
    if v.get("instrumental").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let get = |k| v.get(k).and_then(Value::as_str).filter(|s| !s.trim().is_empty());
    if let Some(s) = get("syncedLyrics") {
        let l = parse_lrc(s);
        if !l.is_empty() {
            return Some(l);
        }
    }
    get("plainLyrics").map(parse_plain).filter(|l| !l.is_empty())
}

/// Pick the best `/api/search` result: closest duration (within 5 s when known),
/// preferring synced lyrics.
pub fn pick_lrclib_result(results: &[Value], duration_s: f64) -> Option<&Value> {
    results
        .iter()
        .filter(|r| r.get("instrumental").and_then(Value::as_bool) != Some(true))
        .filter_map(|r| {
            let d = r.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
            let diff = if duration_s > 0.0 && d > 0.0 { (d - duration_s).abs() } else { 2.5 };
            if diff > 5.0 {
                return None;
            }
            let synced = r.get("syncedLyrics").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
            let plain = r.get("plainLyrics").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
            if !synced && !plain {
                return None;
            }
            Some((r, diff + if synced { 0.0 } else { 10.0 }))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(r, _)| r)
}

/// Strip `(feat. …)` / version decorations to improve LRCLIB matching.
fn clean_title(title: &str) -> String {
    let mut t = title.to_string();
    for pat in [" (feat.", " [feat.", " (with ", " - Remaster", " (Remaster", " - Single", " (Live"] {
        if let Some(i) = t.find(pat) {
            t.truncate(i);
        }
    }
    t.trim().to_string()
}

fn http_get(agent: &ureq::Agent, url: &str, params: &[(&str, &str)]) -> Option<(u16, String)> {
    let mut req = agent.get(url).header("User-Agent", USER_AGENT);
    for (k, v) in params {
        req = req.query(*k, *v);
    }
    let mut resp = req.call().ok()?;
    let status = resp.status().as_u16();
    let body = resp.body_mut().read_to_string().ok()?;
    Some((status, body))
}

/// Fetch lyrics from LRCLIB (blocking). Tries the exact `/api/get` match first, then
/// `/api/search`. Returns `None` on network errors, no match, or instrumental tracks.
pub fn fetch_lrclib(artist: &str, title: &str, album: &str, duration_s: f64) -> Option<Lyrics> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .build()
        .into();
    let dur = format!("{}", duration_s.round() as u64);
    let mut p = vec![("artist_name", artist), ("track_name", title)];
    if !album.is_empty() {
        p.push(("album_name", album));
    }
    if duration_s > 0.0 {
        p.push(("duration", dur.as_str()));
    }
    if let Some((200, body)) = http_get(&agent, &format!("{LRCLIB}/api/get"), &p)
        && let Some(l) = serde_json::from_str::<Value>(&body).ok().and_then(|v| from_lrclib_json(&v))
    {
        return Some(l);
    }
    let clean = clean_title(title);
    let (200, body) = http_get(&agent, &format!("{LRCLIB}/api/search"), &[("artist_name", artist), ("track_name", &clean)])?
    else {
        return None;
    };
    let v: Value = serde_json::from_str(&body).ok()?;
    pick_lrclib_result(v.as_array()?, duration_s).and_then(from_lrclib_json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_formats() {
        assert_eq!(parse_time("1:02.345"), Some(62_345));
        assert_eq!(parse_time("62.345"), Some(62_345));
        assert_eq!(parse_time("00:01:02.345"), Some(62_345));
        assert_eq!(parse_time("1:00:00"), Some(3_600_000));
        assert_eq!(parse_time("12.5s"), Some(12_500));
        assert_eq!(parse_time("250ms"), Some(250));
        assert_eq!(parse_time("1.5m"), Some(90_000));
        assert_eq!(parse_time("01:02"), Some(62_000));
        assert_eq!(parse_time("0.1"), Some(100));
        assert_eq!(parse_time("  3 "), Some(3000));
        for bad in ["", "abc", "1:2:3:4", "-1", "1.5:00", "nan", "1:x"] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
    }

    #[test]
    fn entities() {
        assert_eq!(decode_entities("a &amp; b &lt;c&gt; &quot;d&quot; &apos;e&apos;"), "a & b <c> \"d\" 'e'");
        assert_eq!(decode_entities("&#39;&#x2019;&#X41;"), "'\u{2019}A");
        assert_eq!(decode_entities("AT&T & &bogus; &"), "AT&T & &bogus; &");
    }

    const LINE_TTML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<tt xmlns="http://www.w3.org/ns/ttml" xmlns:itunes="http://music.apple.com/lyric-ttml-internal" xmlns:ttm="http://www.w3.org/ns/ttml#metadata" itunes:timing="Line" xml:lang="en">
<head><metadata><ttm:agent type="person" xml:id="v1"/><iTunesMetadata><songwriters><songwriter>Someone</songwriter></songwriters></iTunesMetadata></metadata></head>
<body dur="3:30.000">
<div begin="0:12.000" end="0:20.000" itunes:songPart="Verse">
<p begin="0:12.000" end="0:15.500" itunes:key="L1" ttm:agent="v1">Rock &amp; roll &#8217;til <!-- c -->dawn</p>
<p begin="15.5" end="00:00:20.000" itunes:key="L2" ttm:agent="v1">Second   line</p>
</div>
<div itunes:songPart="Chorus"><p begin="1:05.250" end="1:08.000" itunes:key="L3">Chorus <![CDATA[<here>]]></p></div>
</body></tt>"#;

    #[test]
    fn ttml_line_timed() {
        let l = parse_ttml(LINE_TTML);
        assert!(l.synced);
        assert_eq!(l.lines.len(), 3);
        assert_eq!(l.lines[0].text, "Rock & roll \u{2019}til dawn");
        assert_eq!((l.lines[0].start_ms, l.lines[0].end_ms), (12_000, 15_500));
        assert_eq!(l.lines[0].agent.as_deref(), Some("v1"));
        assert_eq!(l.lines[1].text, "Second line");
        assert_eq!((l.lines[1].start_ms, l.lines[1].end_ms), (15_500, 20_000));
        assert_eq!((l.lines[2].start_ms, l.lines[2].end_ms), (65_250, 68_000));
        assert_eq!(l.lines[2].text, "Chorus <here>");
        assert!(l.lines[0].words.is_empty());
        // Songwriter metadata in <head> isn't a lyric.
        assert!(!l.plain_text().contains("Someone"));
    }

    const WORD_TTML: &str = r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:itunes="http://music.apple.com/lyric-ttml-internal" xmlns:ttm="http://www.w3.org/ns/ttml#metadata" itunes:timing="Word"><head><metadata><ttm:agent type="person" xml:id="v1"/></metadata></head><body dur="2:00.000"><div begin="1.000" end="9.000"><p begin="1.000" end="4.000" itunes:key="L1" ttm:agent="v1"><span begin="1.000" end="1.400">Hel</span><span begin="1.400" end="1.900">lo</span> <span begin="2.000" end="2.500">dar</span><span begin="2.500" end="3.000">ling&apos;s</span><span ttm:role="x-bg"><span begin="3.100" end="3.500">(oh</span> <span begin="3.500" end="3.900">yeah)</span></span></p><p itunes:key="L2" ttm:agent="v2"><span begin="00:00:05.000" end="00:00:05.500">Duet</span> <span begin="0:05.600" end="0:06.000">part</span></p></div></body></tt>"#;

    #[test]
    fn ttml_word_timed() {
        let l = parse_ttml(WORD_TTML);
        assert!(l.synced);
        assert_eq!(l.lines.len(), 2);
        let a = &l.lines[0];
        assert_eq!(a.text, "Hello darling's");
        assert_eq!(a.background.as_deref(), Some("oh yeah"));
        let w: Vec<_> = a.words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(w, vec!["Hel", "lo ", "dar", "ling's"]);
        assert_eq!(a.words.iter().map(|w| w.text.as_str()).collect::<String>(), a.text);
        assert_eq!((a.words[1].start_ms, a.words[1].end_ms), (1400, 1900));
        // <p> without begin/end takes them from its spans.
        let b = &l.lines[1];
        assert_eq!((b.start_ms, b.end_ms), (5000, 6000));
        assert_eq!(b.text, "Duet part");
        assert_eq!(b.agent.as_deref(), Some("v2"));
    }

    #[test]
    fn lrc_export_round_trips() {
        assert_eq!(lrc_stamp(62_345), "01:02.35");
        assert_eq!(lrc_stamp(0), "00:00.00");
        let l = parse_ttml(WORD_TTML);
        let lrc = l.to_lrc();
        assert!(lrc.starts_with("[00:01.00]<00:01.00>Hel<00:01.40>lo <00:01.90><00:02.00>dar"), "{lrc}");
        let back = parse_lrc(&lrc);
        assert!(back.synced);
        assert_eq!(back.lines.len(), l.lines.len());
        for (a, b) in l.lines.iter().zip(&back.lines) {
            assert_eq!(a.text, b.text);
            assert_eq!(a.start_ms, b.start_ms);
            let wa: Vec<_> = a.words.iter().map(|w| (w.start_ms, w.end_ms, w.text.trim())).collect();
            let wb: Vec<_> = b.words.iter().map(|w| (w.start_ms, w.end_ms, w.text.trim())).collect();
            assert_eq!(wa, wb);
        }
        // Line-timed and unsynced lyrics.
        let lt = parse_lrc("[00:01.00]One\n[00:03.50]Two");
        assert_eq!(lt.to_lrc(), "[00:01.00]One\n[00:03.50]Two");
        let plain = parse_plain("a\nb");
        assert_eq!(plain.to_lrc(), "a\nb");
    }

    #[test]
    fn ttml_pretty_printed_and_unsynced() {
        let pretty = "<tt><body><div>\n  <p begin=\"1s\" end=\"2s\">\n    <span begin=\"1s\" end=\"1.5s\">One</span>\n    <span begin=\"1.5s\" end=\"2s\">two</span>\n  </p>\n</div></body></tt>";
        let l = parse_ttml(pretty);
        assert_eq!(l.lines[0].text, "One two");
        assert_eq!(l.lines[0].words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), vec!["One ", "two"]);

        let none = r#"<tt itunes:timing="None"><body><div><p>First</p><p>Second &amp; last</p></div></body></tt>"#;
        let l = parse_ttml(none);
        assert!(!l.synced);
        assert_eq!(l.plain_text(), "First\nSecond & last");
        assert_eq!(l.line_at(1000), None);

        assert!(parse_ttml("").lines.is_empty());
        assert!(parse_ttml("<tt><body><p begin='1' end='2'>broken").lines.is_empty());
        let single_quoted = parse_ttml("<tt><body><p begin='1' end='2'>ok</p></body></tt>");
        assert_eq!(single_quoted.lines[0].start_ms, 1000);
    }

    #[test]
    fn lrc_basic() {
        let src = "[ar:Artist]\n[ti:Title]\n[length: 03:20]\n[00:01.00]First\n[00:05.50][01:00.00]Repeated chorus\n[00:03.20]Second\n[00:10.00]\n";
        let l = parse_lrc(src);
        assert!(l.synced);
        let t: Vec<_> = l.lines.iter().map(|x| (x.start_ms, x.text.as_str())).collect();
        assert_eq!(
            t,
            vec![(1000, "First"), (3200, "Second"), (5500, "Repeated chorus"), (10_000, ""), (60_000, "Repeated chorus")]
        );
        assert_eq!(l.lines[0].end_ms, 3200);
        assert_eq!(l.lines[4].end_ms, 65_000);
    }

    #[test]
    fn lrc_offset_and_formats() {
        let l = parse_lrc("[offset:+500]\n[00:02.00]a\n[0:03.123]b\n[00:00:04.5]c\n");
        let s: Vec<_> = l.lines.iter().map(|x| x.start_ms).collect();
        assert_eq!(s, vec![1500, 2623, 4000]);
        let l = parse_lrc("[offset:-1000]\n[00:02.00]a\n");
        assert_eq!(l.lines[0].start_ms, 3000);
        let l = parse_lrc("[offset:+5000]\n[00:02.00]a\n");
        assert_eq!(l.lines[0].start_ms, 0);
    }

    #[test]
    fn lrc_enhanced_words() {
        let l = parse_lrc("[00:00.50]ünïcødé <b>\n[00:01.00]<00:01.00>Hello <00:01.50>big <00:02.00>world\n[00:03.00]next\n");
        assert_eq!(l.lines[0].text, "ünïcødé <b>");
        let w = &l.lines[1].words;
        assert_eq!(l.lines[1].text, "Hello big world");
        assert_eq!(w.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), vec!["Hello ", "big ", "world"]);
        assert_eq!((w[2].start_ms, w[2].end_ms), (2000, 3000));
        assert!(l.lines[2].words.is_empty());
    }

    #[test]
    fn lrc_unsynced_fallback() {
        let l = parse_lrc("[ar:X]\n\nJust some\ntext\n\nmore\n\n");
        assert!(!l.synced);
        assert_eq!(l.plain_text(), "Just some\ntext\n\nmore");
        assert_eq!(l.line_at(0), None);
        assert!(parse_lrc("").lines.is_empty());
        // Bracketed text that isn't a tag is lyric text.
        let l = parse_lrc("[Chorus]\nla la\n");
        assert_eq!(l.plain_text(), "[Chorus]\nla la");
    }

    #[test]
    fn line_lookup() {
        let l = parse_ttml(LINE_TTML);
        assert_eq!(l.line_at(0), None);
        assert_eq!(l.line_at(11_999), None);
        assert_eq!(l.line_at(12_000), Some(0));
        assert_eq!(l.line_at(15_499), Some(0));
        assert_eq!(l.line_at(15_500), Some(1));
        assert_eq!(l.line_at(21_000), Some(1), "within grace");
        assert_eq!(l.line_at(30_000), None, "instrumental gap");
        assert_eq!(l.line_at_or_before(30_000), Some(1));
        assert_eq!(l.line_at(65_250), Some(2));
        assert_eq!(l.line_at(10_000_000), None);
        assert_eq!(l.text_at(13_000), Some("Rock & roll \u{2019}til dawn"));
        let e = parse_lrc("[00:01.00]a\n[00:02.00]\n[00:03.00]b");
        assert_eq!(e.text_at(2500), None);
        // Large random check against linear scan.
        let mut src = String::new();
        for i in 0..500 {
            src.push_str(&format!("[{:02}:{:02}.{:02}]l{i}\n", i * 3 / 60, i * 3 % 60, 0));
        }
        let l = parse_lrc(&src);
        let mut rng = fastrand::Rng::with_seed(1);
        for _ in 0..2000 {
            let ms = rng.u64(0..1_600_000);
            let lin = l.lines.iter().rposition(|x| x.start_ms <= ms);
            assert_eq!(l.line_at_or_before(ms), lin);
        }
    }

    #[test]
    fn lrclib_json() {
        let v: Value = serde_json::from_str(
            r#"{"id":1,"trackName":"T","artistName":"A","albumName":"Al","duration":200.0,"instrumental":false,
                "plainLyrics":"a\nb","syncedLyrics":"[00:01.00]a\n[00:02.00]b"}"#,
        )
        .unwrap();
        assert!(from_lrclib_json(&v).unwrap().synced);
        let v2: Value = serde_json::from_str(r#"{"plainLyrics":"a\nb","syncedLyrics":null}"#).unwrap();
        let l = from_lrclib_json(&v2).unwrap();
        assert!(!l.synced && l.lines.len() == 2);
        let inst: Value = serde_json::from_str(r#"{"instrumental":true,"plainLyrics":null,"syncedLyrics":null}"#).unwrap();
        assert!(from_lrclib_json(&inst).is_none());
        assert!(from_lrclib_json(&serde_json::json!({"plainLyrics":"  "})).is_none());
    }

    #[test]
    fn lrclib_pick() {
        let rs: Vec<Value> = serde_json::from_str(
            r#"[{"id":1,"duration":300,"syncedLyrics":"[00:01.00]x"},
                {"id":2,"duration":201,"plainLyrics":"x","syncedLyrics":null},
                {"id":3,"duration":203,"syncedLyrics":"[00:01.00]x"},
                {"id":4,"duration":200,"instrumental":true}]"#,
        )
        .unwrap();
        assert_eq!(pick_lrclib_result(&rs, 200.0).unwrap()["id"], 3);
        assert_eq!(pick_lrclib_result(&rs, 400.0), None);
        assert_eq!(pick_lrclib_result(&rs[1..2], 0.0).unwrap()["id"], 2);
        assert_eq!(clean_title("Song (feat. X) "), "Song");
        assert_eq!(clean_title("Song - Remastered 2011"), "Song");
    }

    /// Live network test — run manually: `cargo test --lib -- --ignored lrclib`.
    #[test]
    #[ignore]
    fn lrclib_live() {
        let l = fetch_lrclib("Daft Punk", "One More Time", "Discovery", 320.0).expect("lyrics");
        assert!(l.lines.len() > 5);
        eprintln!("synced={} first={:?}", l.synced, l.lines.first().map(|x| (&x.text, x.start_ms)));
    }
}
