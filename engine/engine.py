#!/usr/bin/env python3
"""amlite playback engine.

Headless MusicKit JS v3 host on PySide6 QtWebEngine (Widevine CDM for DRM).
Talks newline-delimited JSON over stdin/stdout; see docs/ARCHITECTURE.md.

    python3 -I engine/engine.py            # real engine
    python3 -I engine/engine.py --mock     # pure-Python fake engine (no Qt, no token)

stdout carries protocol lines only.  Everything else (Qt/Chromium chatter,
debug logs) goes to stderr.
"""

import argparse
import base64
import glob
import json
import math
import os
import queue
import random
import re
import signal
import sys
import threading
import time

ENGINE_VERSION = "0.1.6"
MUSICKIT_URL = "https://js-cdn.music.apple.com/musickit/v3/musickit.js"
DEFAULT_ORIGIN = "https://amlite.app/"

# --------------------------------------------------------------------------
# stdout protocol channel
# --------------------------------------------------------------------------

_out_lock = threading.Lock()
_proto = None  # text stream for protocol lines


def _setup_stdio():
    """Keep a private dup of fd 1 for protocol output and point fd 1 at stderr,
    so stray native/Chromium prints can never corrupt the protocol stream."""
    global _proto
    try:
        sys.stdout.flush()
    except Exception:
        pass
    fd = os.dup(1)
    os.dup2(2, 1)
    _proto = os.fdopen(fd, "w", encoding="utf-8", buffering=1, newline="\n")
    sys.stdout = sys.stderr


def send(obj):
    line = json.dumps(obj, ensure_ascii=False, separators=(",", ":"))
    with _out_lock:
        try:
            _proto.write(line + "\n")
            _proto.flush()
        except (BrokenPipeError, ValueError, OSError):
            pass


def respond_ok(rid, data=None):
    send({"id": rid, "ok": True, "data": {} if data is None else data})


def respond_err(rid, msg):
    send({"id": rid, "ok": False, "error": str(msg)})


def event(name, **fields):
    obj = {"event": name}
    obj.update(fields)
    send(obj)


DEBUG = bool(os.environ.get("AMLITE_DEBUG"))


def elog(*a):
    print("[amlite-engine]", *a, file=sys.stderr, flush=True)


def dlog(*a):
    if DEBUG:
        elog(*a)


def parse_request(line):
    """Returns (req, None) or (None, error_message).  req has an int 'id'."""
    try:
        req = json.loads(line)
    except Exception as e:
        return None, "malformed JSON request: %s" % e
    if not isinstance(req, dict):
        return None, "request must be a JSON object"
    rid = req.get("id")
    if not isinstance(rid, int) or isinstance(rid, bool):
        return None, "request without integer id: %s" % line[:200]
    if not isinstance(req.get("cmd"), str):
        return {"id": rid, "cmd": None}, None
    return req, None


def start_stdin_thread(on_line, on_eof):
    # Raw fd reads (no BufferedReader) so a blocked reader never trips the
    # interpreter-shutdown lock check.
    def run():
        buf = b""
        while True:
            try:
                chunk = os.read(0, 65536)
            except InterruptedError:
                continue
            except OSError:
                chunk = b""
            if not chunk:
                if buf.strip():
                    on_line(buf.decode("utf-8", "replace").strip())
                on_eof()
                return
            buf += chunk
            while b"\n" in buf:
                raw, buf = buf.split(b"\n", 1)
                line = raw.decode("utf-8", "replace").strip()
                if line:
                    on_line(line)

    t = threading.Thread(target=run, name="stdin", daemon=True)
    t.start()
    return t


# --------------------------------------------------------------------------
# config / paths / token
# --------------------------------------------------------------------------


def config_dir():
    base = os.environ.get("XDG_CONFIG_HOME") or os.path.expanduser("~/.config")
    return os.path.join(base, "amlite")


def data_dir():
    base = os.environ.get("XDG_DATA_HOME") or os.path.expanduser("~/.local/share")
    return os.path.join(base, "amlite")


def cache_dir():
    base = os.environ.get("XDG_CACHE_HOME") or os.path.expanduser("~/.cache")
    return os.path.join(base, "amlite")


def load_config(path=None):
    """Returns (config_dict, error_or_None).  Missing file = empty config."""
    import tomllib

    path = path or os.path.join(config_dir(), "config.toml")
    try:
        with open(path, "rb") as f:
            return tomllib.load(f), None
    except FileNotFoundError:
        return {}, None
    except Exception as e:
        return {}, "cannot parse %s: %s" % (path, e)


# [playback].quality -> MusicKit.PlaybackBitrate. MusicKit JS only has these two AAC
# tiers (HIGH = 256, STANDARD = 64 kbps); no lossless/Atmos on the web.
QUALITY_BITRATE = {"high": 256, "standard": 64}


def playback_quality(cfg):
    """[playback].quality from the config dict; unknown/missing -> "high"."""
    q = str((cfg.get("playback") or {}).get("quality") or "").strip().lower()
    return q if q in QUALITY_BITRATE else "high"


# [playback].crossfade: seconds over which a track is mixed into the next one (see
# docs/MIXING.md).  When mixing isn't possible: a fade-out over N s, then a fade-in of
# min(N, 3) s after an automatic advance.  0 = off.
CROSSFADE_DEFAULT = 6.0
CROSSFADE_MAX = 12.0
FADE_IN_MAX = 3.0


def clamp_crossfade(v):
    """Number -> seconds clamped to 0..CROSSFADE_MAX; None if v is not a finite number."""
    if isinstance(v, bool) or not isinstance(v, (int, float)):
        return None
    v = float(v)
    if v != v or v in (float("inf"), float("-inf")):
        return None
    return max(0.0, min(CROSSFADE_MAX, v))


def playback_crossfade(cfg):
    """[playback].crossfade from the config dict; missing/invalid -> 6 s, clamped to 0..12."""
    v = clamp_crossfade((cfg.get("playback") or {}).get("crossfade"))
    return CROSSFADE_DEFAULT if v is None else v


def _b64url(b):
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode("ascii")


def _b64url_dec(s):
    return base64.urlsafe_b64decode(s + "=" * (-len(s) % 4))


def jwt_claims(token):
    try:
        h, p, _ = token.split(".")
        return json.loads(_b64url_dec(h)), json.loads(_b64url_dec(p))
    except Exception:
        return None, None


def sign_developer_token(team_id, key_id, key_path, now=None, lifetime=180 * 86400):
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import ec
    from cryptography.hazmat.primitives.asymmetric.utils import decode_dss_signature

    with open(os.path.expanduser(key_path), "rb") as f:
        key = serialization.load_pem_private_key(f.read(), password=None)
    if not isinstance(key, ec.EllipticCurvePrivateKey):
        raise ValueError("private key is not an EC (P-256) key")
    now = int(now if now is not None else time.time())
    header = {"alg": "ES256", "kid": key_id}
    payload = {"iss": team_id, "iat": now, "exp": now + lifetime}
    signing_input = (
        _b64url(json.dumps(header, separators=(",", ":")).encode())
        + "."
        + _b64url(json.dumps(payload, separators=(",", ":")).encode())
    )
    der = key.sign(signing_input.encode("ascii"), ec.ECDSA(hashes.SHA256()))
    r, s = decode_dss_signature(der)
    sig = r.to_bytes(32, "big") + s.to_bytes(32, "big")
    return signing_input + "." + _b64url(sig)


def resolve_developer_token(cfg):
    """Returns (token, error).  Exactly one is non-None."""
    apple = cfg.get("apple") or {}
    tok = str(apple.get("developer_token") or "").strip()
    if tok:
        return tok, None
    team = str(apple.get("team_id") or "").strip()
    kid = str(apple.get("key_id") or "").strip()
    kpath = str(apple.get("private_key_path") or "").strip()
    if team and kid and kpath:
        cache = os.path.join(data_dir(), "devtoken")
        try:
            with open(cache) as f:
                cached = f.read().strip()
            h, p = jwt_claims(cached)
            if (
                h
                and h.get("kid") == kid
                and p.get("iss") == team
                and int(p.get("exp", 0)) - 86400 > time.time()
            ):
                return cached, None
        except Exception:
            pass
        try:
            tok = sign_developer_token(team, kid, kpath)
        except Exception as e:
            return None, "cannot sign developer token from %s: %s" % (kpath, e)
        try:
            os.makedirs(os.path.dirname(cache), exist_ok=True)
            fd = os.open(cache, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
            with os.fdopen(fd, "w") as f:
                f.write(tok + "\n")
        except Exception as e:
            elog("warning: cannot cache developer token:", e)
        return tok, None
    return None, (
        "no developer token configured: set [apple].developer_token, or team_id + key_id + "
        "private_key_path, in %s" % os.path.join(config_dir(), "config.toml")
    )


def _version_key(path):
    m = re.search(r"WidevineCdm/([0-9.]+)/", path)
    if not m:
        return ()
    return tuple(int(x) for x in m.group(1).split(".") if x.isdigit())


def find_widevine(cfg):
    p = str((cfg.get("engine") or {}).get("widevine_path") or "").strip()
    if p:
        p = os.path.expanduser(p)
        if os.path.isdir(p):
            cand = glob.glob(os.path.join(p, "**", "libwidevinecdm.so"), recursive=True)
            p = cand[0] if cand else p
        if os.path.isfile(p):
            return p
        elog("warning: configured widevine_path not found:", p)
    sub = "_platform_specific/linux_x64/libwidevinecdm.so"
    chrome = "/opt/google/chrome/WidevineCdm/" + sub
    if os.path.isfile(chrome):
        return chrome
    cider = sorted(
        glob.glob(os.path.expanduser("~/.config/sh.cider.genten/WidevineCdm/*/" + sub)),
        key=_version_key,
    )
    if cider:
        return cider[-1]
    for pattern in (
        "/opt/google/chrome-beta/WidevineCdm/" + sub,
        "/opt/google/chrome-unstable/WidevineCdm/" + sub,
        "/usr/lib/chromium/WidevineCdm/" + sub,
        "/usr/lib/chromium-browser/WidevineCdm/" + sub,
        "/usr/lib64/chromium-browser/WidevineCdm/" + sub,
        "/usr/lib/chromium/libwidevinecdm.so",
        "/usr/lib/chromium-browser/libwidevinecdm.so",
        "/opt/chromium.org/chromium/WidevineCdm/" + sub,
        os.path.expanduser("~/.config/chromium/WidevineCdm/*/" + sub),
        os.path.expanduser("~/snap/chromium/common/chromium/WidevineCdm/*/" + sub),
        os.path.expanduser(
            "~/.var/app/org.chromium.Chromium/config/chromium/WidevineCdm/*/" + sub
        ),
        os.path.expanduser("~/.local/lib/libwidevinecdm.so"),
    ):
        hits = sorted(glob.glob(pattern), key=_version_key)
        if hits:
            return hits[-1]
    return None


WEB_ORIGIN = "https://music.apple.com/"
WEB_PLAYER_URL = "https://music.apple.com/us/browse"
_BROWSER_UA = ("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) "
               "Chrome/134.0.0.0 Safari/537.36")
_JWT_RE = re.compile(r"eyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{20,}")
# MusicKit.configure({developerToken: someVar, ...}) in the web player's bundle
_DEVTOKEN_VAR_RE = re.compile(r"developerToken:\s*([A-Za-z_$][\w$]*)")
_ASSET_RE = re.compile(r"""["'](/assets/index[^"']*?\.js)["']""")


def web_token_path():
    return os.path.join(data_dir(), "webtoken")


def _token_valid(tok, min_left=86400):
    try:
        h, p = jwt_claims(tok)
        return bool(h) and h.get("alg") == "ES256" and int(p.get("exp", 0)) - min_left > time.time()
    except Exception:
        return False


def cached_web_token():
    try:
        with open(web_token_path()) as f:
            tok = f.read().strip()
    except OSError:
        return None
    return tok if _token_valid(tok) else None


def forget_web_token():
    try:
        os.unlink(web_token_path())
    except OSError:
        pass


def _pick_token(text):
    """The JWT the bundle passes to MusicKit as developerToken, else the first valid one."""
    for m in _DEVTOKEN_VAR_RE.finditer(text):
        vm = re.search(r"(?<![\w$])" + re.escape(m.group(1)) + r"\s*=\s*[\"'](" + _JWT_RE.pattern + r")[\"']", text)
        if vm and _token_valid(vm.group(1)):
            return vm.group(1)
    for m in _JWT_RE.finditer(text):
        if _token_valid(m.group(0)):
            return m.group(0)
    return None


def extract_web_token(html, fetch_asset):
    """Find the MusicKit developer token the Apple Music web player embeds in its JS bundle.
    `fetch_asset(path) -> str`.  Pure apart from fetch_asset, so it is unit-testable."""
    tok = _pick_token(html)
    if tok:
        return tok
    seen = []
    for m in _ASSET_RE.finditer(html):
        if m.group(1) not in seen:
            seen.append(m.group(1))
    for path in seen[:4]:
        tok = _pick_token(fetch_asset(path))
        if tok:
            return tok
    return None


def fetch_web_token(timeout=20):
    """Download the web player's public developer token (user-initiated sign-in only)
    and cache it (0600).  Returns (token, error)."""
    import urllib.request

    def get(url):
        req = urllib.request.Request(url, headers={"User-Agent": _BROWSER_UA, "Accept-Language": "en-US"})
        with urllib.request.urlopen(req, timeout=timeout) as r:
            return r.read().decode("utf-8", "replace")

    try:
        html = get(WEB_PLAYER_URL)
        tok = extract_web_token(html, lambda path: get("https://music.apple.com" + path))
    except Exception as e:
        return None, "could not reach music.apple.com: %s" % e
    if not tok:
        return None, "could not find a developer token on music.apple.com (the web player changed?)"
    try:
        os.makedirs(data_dir(), exist_ok=True)
        fd = os.open(web_token_path(), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "w") as f:
            f.write(tok + "\n")
    except Exception as e:
        elog("warning: cannot cache web token:", e)
    return tok, None


def web_token_allowed(cfg):
    v = (cfg.get("apple") or {}).get("allow_web_token", True)
    return v is True or str(v).lower() in ("1", "true", "yes")


def resolve_token(cfg):
    """Returns (token, source, error); source is "config", "key" or "web"."""
    apple = cfg.get("apple") or {}
    tok, err = resolve_developer_token(cfg)
    if tok:
        return tok, ("config" if str(apple.get("developer_token") or "").strip() else "key"), None
    if web_token_allowed(cfg):
        tok = cached_web_token()
        if tok:
            return tok, "web", None
    return None, None, err


# --------------------------------------------------------------------------
# signed-out mode: no developer token yet.  No Qt is loaded; the app shows a
# "Sign in with Apple" button which sends fetchToken, then restarts the engine.
# --------------------------------------------------------------------------


def run_needs_token(cfg, message):
    allowed = web_token_allowed(cfg)
    event("ready", authorized=False, storefront="", version=ENGINE_VERSION, needsToken=True,
          webTokenAllowed=allowed)
    q = queue.Queue()
    start_stdin_thread(q.put, lambda: q.put(None))
    while True:
        line = q.get()
        if line is None:
            return 0
        req, err = parse_request(line)
        if err:
            event("error", message=err, fatal=False)
            continue
        cmd = req["cmd"]
        if cmd == "quit":
            respond_ok(req["id"])
            return 0
        if cmd == "fetchToken":
            if not allowed:
                respond_err(req["id"], "web token fetching is disabled ([apple].allow_web_token = false)")
                continue
            tok, ferr = fetch_web_token()
            if tok:
                respond_ok(req["id"], {"restart": True})
            else:
                respond_err(req["id"], ferr)
        elif cmd in ("authorize",):
            respond_err(req["id"], "no developer token yet: " + message)
        else:
            respond_err(req["id"], "signed out (no developer token)")


# --------------------------------------------------------------------------
# failed / degraded mode: no Qt, answers every request with the fatal error
# --------------------------------------------------------------------------


def run_failed(message):
    event("error", message=message, fatal=True)
    q = queue.Queue()
    start_stdin_thread(q.put, lambda: q.put(None))
    while True:
        line = q.get()
        if line is None:
            return 0
        req, err = parse_request(line)
        if err:
            event("error", message=err, fatal=False)
            continue
        if req["cmd"] == "quit":
            respond_ok(req["id"])
            return 0
        respond_err(req["id"], message)


# --------------------------------------------------------------------------
# real engine (QtWebEngine + MusicKit JS)
# --------------------------------------------------------------------------

PAGE_JS = r"""
(function () {
'use strict';
const CFG = window.__AMLITE_CFG;
const QUALITY_BITRATE = {high: 256, standard: 64};  // MusicKit.PlaybackBitrate HIGH / STANDARD
const qualityName = (b) => (Number(b) === QUALITY_BITRATE.standard ? 'standard' : 'high');
const API_METHODS = new Set(['GET', 'POST', 'PUT', 'DELETE']);
let bridge = null;
const outbox = [];
let music = null;

function post(o) {
  const s = JSON.stringify(o);
  if (bridge) bridge.post(s); else outbox.push(s);
}
function ev(name, fields) { post(Object.assign({event: name}, fields || {})); }
function log(m) { ev('log', {message: String(m)}); }
function fatal(m) { post({internal: 'fatal', message: String(m)}); }
// MusicKit keeps the signed-in session in localStorage ("music.<id>.media-user-token" etc.).
// Chromium writes localStorage to disk lazily, so the engine also saves these entries
// itself (0600 file) and restores them on the next start.
function persistSession() {
  const items = {};
  try {
    if (music && music.isAuthorized)
      for (const k of Object.keys(localStorage)) if (k.startsWith('music.')) items[k] = localStorage.getItem(k);
  } catch (e) {}
  post({internal: 'persist', items: items});
}

function errMsg(e) {
  if (e == null) return 'unknown error';
  if (typeof e === 'string') return e;
  const code = e.errorCode || e.code || e.name;
  const msg = e.description || e.message || e.reason;
  const parts = [];
  if (code) parts.push(String(code));
  if (msg && String(msg) !== String(code)) parts.push(String(msg));
  // MKError.responseError keeps the fetch Response in e.data
  const status = e.status || (e.data && typeof e.data.status === 'number' ? e.data.status : 0);
  if (status && !parts.join(' ').includes(String(status))) parts.push('HTTP ' + status);
  if (!parts.length) { try { return JSON.stringify(e); } catch (_) { return String(e); } }
  return parts.join(': ');
}

function withTimeout(p, ms, what) {
  let t;
  return Promise.race([
    Promise.resolve(p).finally(() => clearTimeout(t)),
    new Promise((_, rej) => { t = setTimeout(() => rej(new Error(what + ' timed out after ' + (ms / 1000) + ' s')), ms); }),
  ]);
}

// ---- song downloads ---------------------------------------------------------
// MusicKit fetches a song in byte ranges and never retries: one failed request raises
// loadSegmentError, which destroys the player (and MusicKit drops the underlying cause).
// Retry those requests here, and log why they failed.
const RANGE_RETRY_MS = [500, 1500, 3000];
const origFetch = window.fetch.bind(window);
window.fetch = async function (input, init) {
  const headers = init && init.headers;
  if (!headers || typeof headers.get !== 'function' || !headers.get('Range')) return origFetch(input, init);
  for (let n = 0; ; n++) {
    let res = null, failure = null, why;
    try {
      // a retry goes past the HTTP cache: the cached entry may be what is broken
      res = await origFetch(input, n ? Object.assign({}, init, {cache: 'reload'}) : init);
      const body = await res.arrayBuffer();  // the connection can also drop halfway through
      res = new Response(body, {status: res.status, statusText: res.statusText, headers: res.headers});
      if (res.ok) return res;
      why = 'HTTP ' + res.status;
    } catch (e) { res = null; failure = e; why = errMsg(e); }
    const retry = n < RANGE_RETRY_MS.length && !(res && res.status < 500 && res.status !== 408 && res.status !== 429);
    log('song download failed (' + why + ', attempt ' + (n + 1) + (navigator.onLine ? '' : ', offline') + ')'
        + (retry ? ', retrying' : ''));
    if (!retry) { if (res) return res; throw failure; }
    await new Promise((r) => setTimeout(r, RANGE_RETRY_MS[n]));
  }
};

window.addEventListener('error', (e) => log('page error: ' + (e.message || e)));
window.addEventListener('unhandledrejection', (e) => log('unhandled rejection: ' + errMsg(e.reason)));

// ---- playback state names -------------------------------------------------
const VALID = new Set(['none', 'loading', 'playing', 'paused', 'stopped', 'ended', 'waiting', 'seeking', 'completed']);
const FALLBACK = {0: 'none', 1: 'loading', 2: 'playing', 3: 'paused', 4: 'stopped', 5: 'ended',
                  6: 'seeking', 8: 'waiting', 9: 'stalled', 10: 'completed'};
function stateName(n) {
  if (typeof n === 'string') { return VALID.has(n) ? n : (n === 'stalled' ? 'waiting' : 'none'); }
  let name = null;
  const PS = (window.MusicKit && MusicKit.PlaybackStates) || {};
  for (const k in PS) { if (PS[k] === n && isNaN(Number(k))) { name = k; break; } }
  if (!name) name = FALLBACK[n];
  if (name === 'stalled') name = 'waiting';
  return VALID.has(name) ? name : 'none';
}

// ---- item mapping --------------------------------------------------------
function artTemplate(u) {
  if (!u) return null;
  return String(u).replace('{c}', 'bb').replace('{f}', 'jpg');
}
function mapItem(it) {
  if (!it) return null;
  const a = it.attributes || {};
  const rel = it.relationships || {};
  const first = (r) => (r && r.data && r.data[0] && r.data[0].id) || null;
  let albumId = first(rel.albums);
  if (!albumId && it.container && /album/.test(String(it.container.type || ''))) albumId = it.container.id;
  const url = a.url || null;
  if (!albumId && url) { const m = /\/album\/[^/]+\/(\d+)/.exec(url); if (m) albumId = m[1]; }
  const art = (a.artwork && a.artwork.url) || (it.artwork && it.artwork.url) || null;
  const o = {
    id: it.id,
    type: it.type,
    name: a.name != null ? a.name : it.title,
    artist: a.artistName != null ? a.artistName : it.artistName,
    album: a.albumName != null ? a.albumName : it.albumName,
    artworkUrl: artTemplate(art),
    durationMs: a.durationInMillis != null ? a.durationInMillis : it.playbackDuration,
    isrc: a.isrc != null ? a.isrc : it.isrc,
    genres: a.genreNames || it.genreNames || [],
    artistId: first(rel.artists),
    albumId: albumId,
    url: url,
    trackNumber: a.trackNumber || it.trackNumber || null,
    discNumber: a.discNumber || it.discNumber || null,
    composer: a.composerName || null,
    releaseDate: a.releaseDate || it.releaseDate || null,
    explicit: (a.contentRating || it.contentRating) === 'explicit' ? true : null,
    audioTraits: Array.isArray(a.audioTraits) && a.audioTraits.length ? a.audioTraits : null,
  };
  const cat = a.playParams && a.playParams.catalogId;
  if (cat && cat !== it.id) o.catalogId = String(cat);
  // Library songs (i.xxx) only know library album/artist ids (l.xxx / r.xxx); use the
  // catalog ones once enrichQueue has looked the catalog song up.
  const ci = o.catalogId && catalogInfo.get(o.catalogId);
  if (ci) {
    if (ci.albumId) o.albumId = ci.albumId;
    if (ci.artistId && (!o.artistId || String(o.artistId).startsWith('r.'))) o.artistId = ci.artistId;
    if (!o.url && ci.url) o.url = ci.url;
  }
  for (const k of Object.keys(o)) if (o[k] === undefined || o[k] === null) delete o[k];
  return o;
}

function num(x) { x = Number(x); return Number.isFinite(x) ? x : 0; }

// ---- catalog info for library queue items ---------------------------------
const catalogInfo = new Map();  // catalog song id -> {albumId, artistId, url}, or null while unknown
let enrichPending = Promise.resolve();
function libCatalogId(it) {
  const pp = it && it.attributes && it.attributes.playParams;
  const c = pp && pp.catalogId;
  return c && String(c) !== String(it.id) ? String(c) : null;
}
// One /v1/catalog/{sf}/songs?ids=... lookup (<= 300 ids per request) for the library items
// in the queue, so their Item carries the catalog albumId/artistId/url.
function enrichQueue() {
  const q = music && music.queue;
  const want = [];
  for (const it of (q && q.items) || []) {
    const c = libCatalogId(it);
    if (c && !catalogInfo.has(c)) { catalogInfo.set(c, null); want.push(c); }
  }
  if (!want.length) return enrichPending;
  const sf = CFG.storefront || music.storefrontId || 'us';
  const jobs = [];
  for (let i = 0; i < want.length; i += 300) {
    const chunk = want.slice(i, i + 300);
    jobs.push(music.api.music('/v1/catalog/' + sf + '/songs', {ids: chunk.join(',')}).then((r) => {
      const body = r && r.data !== undefined ? r.data : r;
      for (const s of (body && body.data) || []) {
        const m = mapItem(s);
        catalogInfo.set(String(s.id), {albumId: m.albumId || null, artistId: m.artistId || null, url: m.url || null});
      }
    }).catch((e) => { for (const c of chunk) catalogInfo.delete(c); log('catalog lookup failed: ' + errMsg(e)); }));
  }
  const p = Promise.all([enrichPending].concat(jobs)).then(() => {
    // the now-playing item may have been reported before its lookup finished
    const it = music.nowPlayingItem || (prepared && prepared.item);
    const c = libCatalogId(it);
    if (c && catalogInfo.get(c) && catalogInfo.get(c).albumId) {
      const m = mapItem(it);
      if (m.albumId !== lastItemAlbum) { lastItemAlbum = m.albumId; ev('item', {item: m}); }
    }
  });
  enrichPending = p;
  return p;
}
let lastItemAlbum;
function emitItem() {
  const m = mapItem(music.nowPlayingItem);
  lastItemAlbum = m ? m.albumId : undefined;
  ev('item', {item: m});
}

// ---- crossfade --------------------------------------------------------------
// MusicKit JS has one player, so this is a fade-out over the last `secs` seconds of a
// track and (after an automatic advance only) a fade-in over min(secs, 3) s of the next.
// The fade multiplies the user's volume on the <audio>/<video> elements directly:
// music.volume reads element.volume and MusicKit turns every element `volumechange`
// into playbackVolumeDidChange, so the handler below filters out our own writes and
// `volume` events always report the user's volume (fade.userVol).
const FADE_IN_MAX = 3;
const fade = {
  secs: 0,           // configured fade length (0 = off)
  userVol: 1,        // the user's volume
  gain: 1,           // multiplier currently applied to the media elements
  outSpan: null,     // fade-out running: seconds remaining when it started
  inArmed: false,    // fade-in for the current item (set on a natural transition)
  inStart: null,     // performance.now() of the fade-in's first playing tick
  holdOff: false,    // user skip in flight: no fade-out, next item change is not natural
  holdTimer: null,
  timer: null,
  lastEmitted: null,
};
function clampFade(x) {
  if (typeof x !== 'number' || !Number.isFinite(x)) return null;
  return Math.min(12, Math.max(0, x));
}
const fadeCurve = (x) => Math.sin(Math.min(1, Math.max(0, x)) * Math.PI / 2);  // equal-power
function applyGain(g, force) {
  g = Math.min(1, Math.max(0, g));
  if (!force && Math.abs(g - fade.gain) < 0.002 && (g !== 1 || fade.gain === 1)) return;
  fade.gain = g;
  const v = fade.userVol * g;
  for (const el of document.querySelectorAll('audio, video')) {
    if (el === mix.el) continue;  // the tail deck has its own gain
    try { if (Math.abs(el.volume - v) > 0.0005) el.volume = v; } catch (e) {}
  }
}
// MusicKit assigns the user's volume to a player before it starts an item; re-apply the
// fade just before any element starts playing so a fade-in never begins with a blip.
const origPlay = HTMLMediaElement.prototype.play;
HTMLMediaElement.prototype.play = function () {
  try {
    if (fade.gain !== 1 && this !== mix.el) { const v = fade.userVol * fade.gain; if (Math.abs(this.volume - v) > 0.0005) this.volume = v; }
  } catch (e) {}
  return origPlay.apply(this, arguments);
};
function emitVolume(v) {
  if (fade.lastEmitted !== null && Math.abs(fade.lastEmitted - v) < 1e-4) return;
  fade.lastEmitted = v;
  ev('volume', {value: v});
}
function resetFade() {
  fade.outSpan = null; fade.inArmed = false; fade.inStart = null;
  applyGain(1);
}
function holdFade() {  // before a user skip
  fade.holdOff = true;
  clearTimeout(fade.holdTimer);
  fade.holdTimer = setTimeout(() => { fade.holdOff = false; }, 4000);
  abortMix();
  resetFade();
}
function scheduleFade(ms) {
  if (fade.timer !== null || !music || !music.isPlaying) return;
  if (fade.secs <= 0 && fade.gain === 1 && !fade.inArmed) return;
  fade.timer = setTimeout(fadeTick, ms === undefined ? 50 : ms);
}
function fadeTick() {
  fade.timer = null;
  if (!music) return;
  if (mix.stage === 'handover') return;  // waiting for the next song; mixTail drives the rest
  const playing = !!music.isPlaying;
  let gin = 1, gout = 1;
  if (fade.inArmed) {
    if (fade.inStart === null && playing) fade.inStart = performance.now();
    const span = mix.stage === 'tail' ? mix.win : Math.min(fade.secs, FADE_IN_MAX);
    const x = fade.inStart === null ? 0 : (span > 0 ? (performance.now() - fade.inStart) / 1000 / span : 1);
    // while mixing, never fully silent: Chromium parks silent elements on another clock
    if (x >= 1) { fade.inArmed = false; fade.inStart = null; } else gin = Math.max(MIX_FLOOR, fadeCurve(x));
  }
  const d = num(music.currentPlaybackDuration), t = num(music.currentPlaybackTime);
  const rem = d - t;
  const repeatOne = Number(music.repeatMode) === 1;
  if (fade.outSpan !== null && (fade.holdOff || fade.secs <= 0 || repeatOne || rem > fade.outSpan + 0.5))
    fade.outSpan = null;  // seeked back out of the window, skipped, or disabled
  const win = Math.min(fade.secs, d / 3);
  const gapless = albumContinues();
  if (!gapless && playing && !fade.holdOff && !repeatOne && mixStep(d, t)) return;  // handed over
  if (fade.outSpan === null && playing && !gapless && !fade.holdOff && !repeatOne && fade.secs > 0 && d > 0 && t > 0 && rem <= win)
    fade.outSpan = Math.max(0.05, rem);
  if (fade.outSpan !== null) gout = fadeCurve(Math.max(0, rem) / fade.outSpan);
  applyGain(gin * gout);
  const busy = fade.inArmed || fade.outSpan !== null || rem < win + 1 || mix.stage === 'ready';
  scheduleFade(busy ? 50 : 250);
}
// ---- mixing -------------------------------------------------------------------
// A second MusicKit instance, the "tail deck", plays the last seconds of the outgoing
// song while the main deck (which keeps the queue) moves on to the next one, so the two
// overlap.  Anything going wrong leaves mix.stage idle/failed and the fade above applies.
// Stages: idle -> aligning -> ready -> handover -> tail -> idle.  docs/MIXING.md.
const MIX_LEAD = 15;     // s before the fade point at which the tail deck starts loading
// Seconds the tail deck has to report ahead of the main deck to be heard in step (measured
// on the audio output): signed-out previews need a correction, full songs none.
const PREVIEW_BIAS = 0.045;
const mixBias = () => (music.isAuthorized ? 0 : PREVIEW_BIAS);
const MIX_FLOOR = 0.001; // "silent" without Chromium parking the element on a silent sink
const MIX_MIN_SONG = 30;
const mix = {
  stage: 'idle', failedId: null, failures: 0, disabled: false, stopAfterCurrent: false,
  deck: null, el: null, gen: 0, ops: Promise.resolve(), win: 0, timer: null,
};
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const playerOf = (m) => m && m._mediaItemPlayback && m._mediaItemPlayback._currentPlayer;
function elementOf(m) { const p = playerOf(m); return (p && (p.audio || p.mediaElement)) || null; }
// Exact position in the current song (MusicKit's currentPlaybackTime is whole seconds, and
// gapless transitions keep appending songs to the same element).
function exactTime(m) {
  const p = playerOf(m), el = elementOf(m);
  if (!el) return null;
  return el.currentTime - num(p._buffer && p._buffer.currentTimestampOffset);
}
function nextItem() { const q = music.queue; return (q && q.nextPlayableItem) || null; }
function albumContinues() {  // consecutive album tracks stay gapless: no fade, no mix
  const a = music.nowPlayingItem && music.nowPlayingItem.attributes;
  const n = nextItem();
  const b = n && n.attributes;
  return !!(a && b && a.albumName && a.albumName === b.albumName
            && (a.discNumber || 1) === (b.discNumber || 1) && a.trackNumber && b.trackNumber === a.trackNumber + 1);
}
function mixPossible(d) {
  const it = music.nowPlayingItem;
  return !mix.disabled && !mix.stopAfterCurrent && fade.secs > 0 && fade.userVol > 0 && d >= MIX_MIN_SONG
    && typeof MusicKit.enableMultipleInstances === 'function' && !!it && !/video/i.test(String(it.type))
    && !!nextItem() && !!elementOf(music);
}
// Called from fadeTick while the main deck plays; true = the outgoing song was handed over.
function mixStep(d, t) {
  if (mix.stage === 'tail') return false;
  const win = Math.min(fade.secs, d / 8), rem = d - t;
  const id = music.nowPlayingItem && music.nowPlayingItem.id;
  if (mix.stage === 'idle') {
    if (mix.failedId !== id && rem <= win + MIX_LEAD && rem > win + 3 && mixPossible(d)) prepareMix(win);
    return false;
  }
  if (rem > win + MIX_LEAD + 1 || !mixPossible(d)) { abortMix(); return false; }
  if (rem > win) return false;
  if (mix.stage !== 'ready') { failMix('not lined up in time'); return false; }
  handOver();
  return true;
}
async function tailDeck() {
  if (!mix.deck) {
    MusicKit.enableMultipleInstances();
    const opts = {developerToken: CFG.token, app: {name: 'amlite', build: CFG.build}, suppressErrorDialog: true,
                  bitrate: music.bitrate};
    if (CFG.storefront) opts.storefrontId = CFG.storefront;
    const deck = await withTimeout(MusicKit.configure(opts), 10000, 'second MusicKit instance');
    if (!deck || deck === music) throw new Error('no second MusicKit instance');
    deck.addEventListener('mediaPlaybackError', (e) => failMix('tail deck: ' + errMsg(e && (e.error || e)), e));
    mix.deck = deck;
  }
  return mix.deck;
}
function prepareMix(win) {
  const gen = ++mix.gen;
  const item = music.nowPlayingItem;
  const pp = item.attributes && item.attributes.playParams;
  mix.stage = 'aligning';
  mix.win = win;
  const check = () => { if (gen !== mix.gen) throw new Error('cancelled'); };
  mix.ops = mix.ops.then(async () => {
    check();
    const deck = await tailDeck();
    check();
    if (!!deck.isAuthorized !== !!music.isAuthorized) throw new Error('second instance is not signed in');
    deck.bitrate = music.bitrate;
    if ('privateEnabled' in deck) deck.privateEnabled = true;  // don't report the tail as a play
    deck.autoplayEnabled = false;
    deck.volume = MIX_FLOOR;
    await withTimeout(deck.setQueue({song: String((pp && pp.catalogId) || item.id), startPlaying: false}), 8000, 'tail load');
    check();
    await withTimeout(deck.play(), 8000, 'tail start');
    check();
    const el = elementOf(deck);
    if (!el || el === elementOf(music)) throw new Error('tail deck has no element of its own');
    mix.el = el;
    el.volume = MIX_FLOOR;
    await align(deck, el, check);
    mix.stage = 'ready';
  }).catch((e) => { if (gen === mix.gen) failMix(errMsg(e), e); });
}
function loadedAt(el, t) {  // element ready to play at t, with a little more behind it
  if (el.seeking || el.readyState < 3) return false;
  for (let i = 0; i < el.buffered.length; i++) {
    if (el.buffered.start(i) <= t && el.buffered.end(i) >= Math.min(t + 3, el.duration - 0.5)) return true;
  }
  return false;
}
// Seek the tail deck until it reports mixBias() ahead of the main deck.  Seeking costs some
// time, so aim a little further (`lead`) and correct by the error that is left.
async function align(deck, el, check) {
  // A full song streams in as it plays, and setting the element's time can't go past what
  // is loaded: let MusicKit seek there first, which fetches that part of the song.
  const target = exactTime(music) + 1;
  await withTimeout(deck.seekToTime(target), 8000, 'tail seek');
  for (let i = 0; !loadedAt(el, target) && i < 60; i++) await sleep(100);
  check();
  if (!loadedAt(el, target)) throw new Error('tail did not load');
  let lead = 0.1;
  for (let n = 0; n < 5; n++) {
    const a = exactTime(music), b = exactTime(deck);
    if (a === null || b === null || !music.isPlaying) throw new Error('playback not running');
    el.currentTime += a - b + mixBias() + lead;
    await sleep(200);
    for (let i = 0; el.seeking && i < 40; i++) await sleep(100);
    await sleep(500);
    check();
    const err = exactTime(music) - exactTime(deck) + mixBias();
    if (Math.abs(err) < 0.012) return;
    lead += err;
  }
  throw new Error('could not line the decks up');
}
function handOver() {
  const el = mix.el, deck = mix.deck, gen = mix.gen;
  const err = exactTime(music) - exactTime(deck) + mixBias();
  if (!(Math.abs(err) < 0.03) || el.paused) { failMix('decks drifted apart'); scheduleFade(); return; }
  mix.stage = 'handover';
  log('mixing into the next song (' + mix.win.toFixed(1) + ' s, ' + Math.round(err * 1000) + ' ms)');
  (async () => {
    for (let i = 1; i <= 4; i++) {  // ~40 ms swap between two copies of the same audio
      if (gen !== mix.gen) return;
      el.volume = Math.max(MIX_FLOOR, fade.userVol * i / 4);
      applyGain(Math.max(MIX_FLOOR, 1 - i / 4));
      await sleep(10);
    }
    if (gen !== mix.gen) return;
    mixTail(gen);
    await withTimeout(music.skipToNextItem(), 10000, 'next song');
    // the song change never came: give the main deck its volume back
    setTimeout(() => { if (gen === mix.gen && mix.stage === 'handover') { abortMix(); scheduleFade(); } }, 5000);
  })().catch((e) => { log('mix: ' + errMsg(e)); abortMix(); resetFade(); });
}
function mixTail(gen) {  // fade the outgoing song out over what is left of it
  const el = mix.el, total = Math.max(0.5, mix.win), start = performance.now();
  clearInterval(mix.timer);
  mix.timer = setInterval(() => {
    if (gen !== mix.gen) return;
    const x = (performance.now() - start) / 1000 / total;
    if (x >= 1 || el.ended) {
      if (mix.stage === 'tail') abortMix(); else el.volume = 0;  // still waiting for the next song
      return;
    }
    el.volume = fade.userVol * fadeCurve(1 - x);
  }, 50);
}
function abortMix() {  // stop the tail deck, whatever it is doing
  if (mix.stage === 'idle') return;
  if (mix.stage === 'handover') applyGain(1);  // the main deck was turned down
  mix.gen++;
  mix.stage = 'idle';
  clearInterval(mix.timer);
  const deck = mix.deck, el = mix.el;
  if (el) { el.volume = 0; el.pause(); }
  mix.ops = mix.ops.then(() => deck && withTimeout(deck.stop(), 5000, 'tail stop')).catch((e) => log('mix: ' + errMsg(e)));
}
function failMix(why, e) {
  if (mix.stage === 'idle') return;
  log('mix: ' + why);
  mix.failedId = music.nowPlayingItem && music.nowPlayingItem.id;
  // Apple refusing a second stream, or repeated failures: stop trying until the next start.
  if (++mix.failures >= 3 || /DEVICE_LIMIT|STREAM_UPSELL/.test(why + ' ' + ((e && e.errorCode) || ''))) mix.disabled = true;
  abortMix();
}
function queueInfo() {
  const q = music && music.queue;
  if (!q) return {position: -1, length: 0};
  const len = (typeof q.length === 'number') ? q.length : (q.items ? q.items.length : 0);
  return {position: typeof q.position === 'number' ? q.position : -1, length: len};
}
let lastTime = 0;
function sendTime(force) {
  const now = performance.now();
  if (!force && now - lastTime < 240) return;
  lastTime = now;
  ev('time', {position: num(music.currentPlaybackTime), duration: num(music.currentPlaybackDuration)});
}

// ---- prepared (paused) queue / start time -------------------------------------
// setQueue {paused:true} loads the queue without playing: MusicKit then has no
// nowPlayingItem, so the engine reports the item that `play` will start itself.
let prepared = null;  // {item: MediaItem, startTime} until that item starts playing
let startSeek = null; // {id, t}: fallback when MusicKit's playOptions are unavailable
function queueTarget() {
  const q = music.queue;
  if (!q) return null;
  if (typeof q.position === 'number' && q.position >= 0) return q.items[q.position] || null;
  return q.nextPlayableItem || (q.items && q.items[0]) || null;
}
// MusicKit v3's own setQueue({startTime}) stores the start time for queue.nextPlayableItem,
// which is the item *after* startWith once startWith is given. Store it for the item that
// will really play: _mediaItemPlayback.playOptions (Map id -> {startTime}) is what
// changeToMediaAtIndex/_playAccordingToPlaybackType read; fall back to a seek once it plays.
function setStartTime(t) {
  const it = queueTarget();
  if (!it) return;
  const mip = music._mediaItemPlayback;
  if (mip && mip.playOptions instanceof Map) {
    mip.playOptions.set(it.id, Object.assign({}, mip.playOptions.get(it.id), {startTime: t}));
    startSeek = null;
  } else startSeek = {id: it.id, t: t};
}

function wire() {
  const on = (n, f) => music.addEventListener(n, (e) => { try { f(e); } catch (err) { log(n + ' handler: ' + errMsg(err)); } });
  on('playbackStateDidChange', (e) => {
    const s = (e && e.state !== undefined) ? e.state : music.playbackState;
    const name = stateName(s);
    if (prepared && !music.nowPlayingItem && name !== 'playing' && name !== 'loading') return;  // keep "paused"
    ev('state', {state: name});
    if (name === 'playing' && startSeek && music.nowPlayingItem && music.nowPlayingItem.id === startSeek.id) {
      const t = startSeek.t; startSeek = null;
      music.seekToTime(t).catch((err) => log('start seek: ' + errMsg(err)));
    }
    sendTime(true);
    if (mix.stage === 'handover') return;  // skipping passes through stopped/loading
    if (name === 'completed' || name === 'stopped') { abortMix(); resetFade(); }
    else scheduleFade();
  });
  on('playbackTimeDidChange', () => { if (!prepared || music.nowPlayingItem) sendTime(false); });
  on('playbackDurationDidChange', () => { if (!prepared || music.nowPlayingItem) sendTime(true); });
  on('nowPlayingItemDidChange', () => {
    if (mix.stage === 'handover' && !music.nowPlayingItem) return;
    if (prepared && !music.nowPlayingItem) return;  // MusicKit's stop() inside setQueue
    if (prepared && prepared.item.id !== music.nowPlayingItem.id) {
      // skipped away from the prepared item: don't resume it mid-song later
      const mip = music._mediaItemPlayback;
      if (mip && mip.playOptions instanceof Map) mip.playOptions.delete(prepared.item.id);
    }
    prepared = null;
    // natural transition = the old item was fading out and nobody skipped
    const mixed = mix.stage === 'handover' && !!music.nowPlayingItem;
    if (mixed) { mix.stage = 'tail'; mix.failures = 0; }
    else if (mix.stage === 'aligning' || mix.stage === 'ready') abortMix();
    const natural = mixed || (fade.outSpan !== null && !fade.holdOff && fade.secs > 0 && !!music.nowPlayingItem);
    fade.holdOff = false; clearTimeout(fade.holdTimer);
    fade.outSpan = null; fade.inArmed = natural; fade.inStart = null;
    applyGain(mixed ? MIX_FLOOR : natural ? 0 : 1);
    scheduleFade();
    emitItem(); ev('queue', queueInfo());
  });
  on('queuePositionDidChange', () => ev('queue', queueInfo()));
  on('queueItemsDidChange', () => { ev('queue', queueInfo()); enrichQueue(); });
  on('playbackVolumeDidChange', () => {
    const v = num(music.volume);
    if (fade.gain !== 1) {
      if (Math.abs(v - fade.userVol * fade.gain) < 0.002) return;  // our own fade write
      // MusicKit re-applied the user's volume (new player) or the volume really changed
      if (Math.abs(v - fade.userVol) >= 0.002) fade.userVol = v;
      applyGain(fade.gain, true);
    } else fade.userVol = v;
    emitVolume(fade.userVol);
  });
  on('authorizationStatusDidChange', () => { ev('auth', {authorized: !!music.isAuthorized}); setTimeout(persistSession, 0); });
  on('mediaPlaybackError', (e) => ev('error', {message: 'playback error: ' + errMsg(e && (e.error || e)), fatal: false}));
  on('storefrontIdentifierDidChange', () => log('storefront: ' + music.storefrontId));
}

// ---- commands -------------------------------------------------------------
// Apple rejects a whole batch when one id in it can't be resolved (withdrawn, not sold in
// this storefront): drop the ids its error names and add the rest.
async function addToQueue(method, list) {
  for (;;) {
    try { await music[method]({songs: list}); return; }
    catch (e) {
      const m = /could not be resolved:(.*)/.exec(errMsg(e));
      const bad = new Set(m ? m[1].split(/[\s,]+/) : []);
      const rest = list.filter((id) => !bad.has(id));
      if (!rest.length || rest.length === list.length) throw e;
      log(method + ': left out unavailable ' + list.filter((id) => bad.has(id)).join(', '));
      list = rest;
    }
  }
}
function ids(req) {
  const v = req.ids;
  if (!Array.isArray(v) || !v.length) throw new Error('ids must be a non-empty array');
  return v.map(String);
}

// ---- queue editing ----------------------------------------------------------
// MusicKit v3 has no public queue-editing API. Its Queue class (music.queue) keeps
// `_queueItems` (QueueItem {item, isAutoplay}) and `_itemIDs` in sync through
// spliceQueueItems(start, deleteCount, queueItems), which also publishes `queueModified`
// (the shuffler updates its unshuffled order) and `queueItemsDidChange` (the serial
// controller re-prepares queue.nextPlayableItem; skipping / the natural end of a track
// read queue.nextPlayableItemIndex, so the new order is followed). splice() is the same
// with MediaItems (it loses the autoplay flag): only used if spliceQueueItems is missing.
// Neither moves queue.position, so edits before the current item adjust `_position`.
function editableQueue() {
  const q = music && music.queue;
  if (!q || !Array.isArray(q.items)) throw new Error('no queue');
  if (typeof q.spliceQueueItems !== 'function' && typeof q.splice !== 'function')
    throw new Error('this MusicKit version cannot edit the queue');
  return q;
}
function qSplice(q, start, del, add) {
  if (typeof q.spliceQueueItems === 'function') return q.spliceQueueItems(start, del, add || []);
  return q.splice(start, del, add || []);
}
function qIndex(q, v, what) {
  if (!Number.isInteger(v)) throw new Error(what + ' must be an integer');
  if (v < 0 || v >= q.items.length) throw new Error(what + ' out of range: ' + v);
  return v;
}
function qPos(q) { return typeof q.position === 'number' ? q.position : -1; }
function removeFromQueue(req) {
  const q = editableQueue();
  const i = qIndex(q, req.index, 'index');
  const pos = qPos(q);
  if (i === pos) throw new Error('cannot remove the current item');
  qSplice(q, i, 1);
  if (i < pos) {
    if (typeof q._position === 'number') q._position = pos - 1; else q.position = pos - 1;
  }
}
function moveInQueue(req) {
  const q = editableQueue();
  const from = qIndex(q, req.from, 'from'), to = qIndex(q, req.to, 'to');
  const pos = qPos(q);
  if (from === pos || to === pos) throw new Error('cannot move the current item');
  if (from < pos || to < pos) throw new Error('only upcoming items can be moved');
  if (from === to) return;
  const moved = qSplice(q, from, 1);
  qSplice(q, to, 0, moved);
}
function clearQueue() {
  const q = editableQueue();
  const start = qPos(q) + 1;
  if (start < q.items.length) qSplice(q, start, q.items.length - start);
}

// ---- stations -----------------------------------------------------------------
function stationSeed(req) {
  if (Array.isArray(req.ids) && req.ids.length) return String(req.ids[0]);
  if (typeof req.itemId === 'string' && req.itemId) return req.itemId;
  throw new Error('ids must be a non-empty array');
}
function apiData(r) { return r && r.data !== undefined ? r.data : r; }
// Up to 10 song ids of an album / playlist (library or catalog) to seed a station.
async function seedSongs(kind, id) {
  const sf = CFG.storefront || music.storefrontId || 'us';
  const lib = kind === 'album' ? id.startsWith('l.') : (id.startsWith('p.') || id.startsWith('i.'));
  const path = lib ? '/v1/me/library/' + kind + 's/' + id + '/tracks'
                   : '/v1/catalog/' + sf + '/' + kind + 's/' + id + '/tracks';
  const body = apiData(await music.api.music(path, {limit: 100}));
  const songs = ((body && body.data) || []).filter((x) => /(^|-)songs$/.test(String(x.type)));
  if (!songs.length) throw new Error('no songs to seed a station from');
  const step = Math.max(1, songs.length / 10);
  const out = [];
  for (let i = 0; i < songs.length && out.length < 10; i += step) out.push(String(songs[Math.floor(i)].id));
  return out;
}
async function startStation(req) {
  const id = stationSeed(req);
  const kind = req.kind;
  holdFade();
  prepared = null; startSeek = null;
  if (kind === 'song') {
    // POST /v1/me/stations/continuous seeded with the song, then setQueue({item: station})
    await music.setStationQueue({song: id, startPlaying: true});
  } else if (kind === 'artist') {
    // The catalog artist's own station (relationships.station); setStationQueue({artist})
    // posts the artist id as a *song* seed, so it is only the fallback.
    let st = null;
    try {
      const sf = CFG.storefront || music.storefrontId || 'us';
      const body = apiData(await music.api.music('/v1/catalog/' + sf + '/artists/' + id, {include: 'station'}));
      const rel = body && body.data && body.data[0] && body.data[0].relationships;
      st = rel && rel.station && rel.station.data && rel.station.data[0] && rel.station.data[0].id;
    } catch (e) { log('artist station lookup: ' + errMsg(e)); }
    if (st) await music.setQueue({station: String(st), startPlaying: true});
    else await music.setStationQueue({artist: id, startPlaying: true});
  } else if (kind === 'album' || kind === 'playlist') {
    // setStationQueue only takes song/artist seeds (or real station ids): seed a continuous
    // station with up to 10 of the container's songs, like MusicKit's own autoplay does.
    const seeds = await seedSongs(kind, id);
    const loader = music.services && music.services.itemLoader;
    if (loader && typeof loader.createAutoplayStation === 'function') {
      const r = await loader.createAutoplayStation(seeds.map((s) => ({id: s, kind: 'song'})), {withTracks: false});
      await music.setQueue({item: r.station, startPlaying: true});
    } else await music.setStationQueue({song: seeds[0], startPlaying: true});
  } else throw new Error('kind must be song, artist, album or playlist');
  if (!music.isPlaying) await music.play();
}

async function dispatch(req) {
  switch (req.cmd) {
    case 'api': {
      if (typeof req.path !== 'string' || !req.path.startsWith('/')) throw new Error('path must start with /');
      const method = req.method == null ? 'GET' : String(req.method).toUpperCase();
      if (!API_METHODS.has(method)) throw new Error('method must be GET, POST, PUT or DELETE');
      if (req.body != null && (typeof req.body !== 'object' || Array.isArray(req.body)))
        throw new Error('body must be a JSON object');
      let path = req.path;
      if (CFG.storefront) path = path.split('{{storefrontId}}').join(CFG.storefront);
      // music.api.music(path, queryParams, {fetchOptions}) — APISession.request; the fetch
      // options are merged over the session's (auth headers kept, headers merged).
      const opts = {};
      if (method !== 'GET' || req.body != null) {
        opts.fetchOptions = {method: method};
        if (req.body != null) {
          opts.fetchOptions.body = JSON.stringify(req.body);
          opts.fetchOptions.headers = {'Content-Type': 'application/json'};
        }
      }
      const r = await music.api.music(path, req.params || {}, opts);
      // r = {request, response, data}; data is undefined for empty bodies (202/204)
      const d = r ? r.data : undefined;
      return d !== undefined && d !== null && typeof d === 'object' ? d : {};
    }
    case 'authorize': {
      if (!music.isAuthorized) { await music.authorize(); }
      persistSession();
      post({internal: 'authDone'});
      return {authorized: !!music.isAuthorized};
    }
    case 'unauthorize': await music.unauthorize(); return {};
    case 'setQueue': {
      const list = ids(req);
      holdFade();
      const opts = {};
      switch (req.kind) {
        case 'song': opts.song = list[0]; break;
        case 'songs': opts.songs = list; break;
        case 'album': opts.album = list[0]; break;
        case 'playlist': opts.playlist = list[0]; break;
        case 'station': opts.station = list[0]; break;
        default: throw new Error('unknown queue kind: ' + req.kind);
      }
      const startTime = req.startTime == null ? 0 : Number(req.startTime);
      if (!Number.isFinite(startTime) || startTime < 0) throw new Error('startTime must be a number >= 0');
      const paused = req.paused === true;
      if (typeof req.shuffle === 'boolean') music.shuffleMode = req.shuffle ? 1 : 0;
      if (Number.isInteger(req.startIndex)) opts.startWith = req.startIndex;
      else if (paused) opts.startWith = 0;  // so queue.position points at the prepared item
      prepared = null; startSeek = null;
      opts.startPlaying = false;
      await music.setQueue(opts);
      if (startTime > 0) setStartTime(startTime);
      if (!paused) {
        if (!music.isPlaying) await music.play();
        return {};
      }
      if (music.isPlaying) await music.pause();
      const it = queueTarget();
      if (it && !music.nowPlayingItem) {
        prepared = {item: it, startTime: startTime};
        const m = mapItem(it);
        lastItemAlbum = m ? m.albumId : undefined;
        ev('item', {item: m});
        ev('queue', queueInfo());
        ev('state', {state: 'paused'});
        ev('time', {position: startTime, duration: num(it.playbackDuration) / 1000});
      }
      return {};
    }
    case 'play': await music.play(); return {};
    case 'pause': abortMix(); await music.pause(); resetFade(); return {};
    case 'toggle':
      if (music.isPlaying) { abortMix(); await music.pause(); resetFade(); } else await music.play();
      return {};
    case 'next': holdFade(); await music.skipToNextItem(); return {};
    case 'previous': holdFade(); await music.skipToPreviousItem(); return {};
    case 'stop': abortMix(); resetFade(); prepared = null; await music.stop(); return {};
    case 'seek':
      abortMix();
      resetFade();
      if (prepared && !music.nowPlayingItem) {  // paused, prepared queue: move the start time
        const t = Math.min(Math.max(0, num(req.position)), num(prepared.item.playbackDuration) / 1000 || Infinity);
        prepared.startTime = t;
        setStartTime(t);
        ev('time', {position: t, duration: num(prepared.item.playbackDuration) / 1000});
        return {};
      }
      await music.seekToTime(num(req.position));
      scheduleFade();
      return {};
    case 'volume': {
      const v = Math.min(1, Math.max(0, num(req.value)));
      fade.userVol = v;
      music.volume = v;  // MusicKit's player state (new players get it) + the element
      if (fade.gain !== 1) applyGain(fade.gain, true);
      emitVolume(v);
      return {};
    }
    case 'setCrossfade': {
      const s = clampFade(req.seconds);
      if (s === null) throw new Error('seconds must be a number');
      fade.secs = s;
      abortMix();
      if (s === 0) resetFade(); else scheduleFade();
      return {seconds: s};
    }
    case 'setStopAfterCurrent':  // sleep timer "end of song": the next one must not start early
      mix.stopAfterCurrent = !!req.on;
      if (mix.stopAfterCurrent && mix.stage !== 'tail') abortMix();
      return {};
    case 'playNext': await addToQueue('playNext', ids(req)); return {};
    case 'playLater': await addToQueue('playLater', ids(req)); return {};
    case 'changeToIndex':
      if (!Number.isInteger(req.index)) throw new Error('index must be an integer');
      holdFade();
      await music.changeToMediaAtIndex(req.index); return {};
    case 'setAutoplay': music.autoplayEnabled = !!req.on; return {};
    case 'setQuality': {
      // Takes effect from the next item MusicKit prepares (the bitrate picks the HLS/asset flavor).
      const b = QUALITY_BITRATE[req.quality];
      if (!b) throw new Error('quality must be "high" or "standard"');
      music.bitrate = b;
      return {quality: qualityName(music.bitrate)};
    }
    case 'setRepeat': {
      const m = Number(req.mode);
      if (![0, 1, 2].includes(m)) throw new Error('mode must be 0, 1 or 2');
      music.repeatMode = m;
      if (m === 1 && mix.stage !== 'tail') abortMix();
      return {};
    }
    case 'setShuffle': music.shuffleMode = req.on ? 1 : 0; return {};
    case 'removeFromQueue': removeFromQueue(req); ev('queue', queueInfo()); return {};
    case 'moveInQueue': moveInQueue(req); ev('queue', queueInfo()); return {};
    case 'clearQueue': clearQueue(); ev('queue', queueInfo()); return {};
    case 'startStation': await startStation(req); return {};
    case 'getQueue': {
      try { await withTimeout(enrichQueue(), 5000, 'catalog lookup'); } catch (e) { log(errMsg(e)); }
      const q = music.queue;
      return {position: queueInfo().position, items: q && q.items ? q.items.map(mapItem) : []};
    }
    default: throw new Error('unknown cmd: ' + req.cmd);
  }
}

// Before the engine exits: end playback, so MusicKit closes its stream (both decks)
// instead of the page just disappearing under it.
window.__amlite_shutdown = function () {
  const stopped = () => post({internal: 'stopped'});
  if (!music) { stopped(); return; }
  abortMix();
  prepared = null;
  withTimeout(Promise.all([mix.ops, music.stop()]), 2000, 'stop on quit')
    .catch((e) => log('stop on quit: ' + errMsg(e))).then(stopped);
};

window.__amlite_cmd = function (req) {
  const ms = req.cmd === 'authorize' ? 600000 : 60000;
  withTimeout(dispatch(req), ms, req.cmd)
    .then((data) => post({id: req.id, ok: true, data: data === undefined || data === null ? {} : data}))
    .catch((e) => post({id: req.id, ok: false, error: errMsg(e)}));
  return true;
};

// ---- startup -------------------------------------------------------------
function loadMusicKit() {
  return new Promise((resolve, reject) => {
    let done = false;
    const finish = (err) => {
      if (done) return;
      done = true;
      clearInterval(poll); clearTimeout(to);
      if (err) reject(err); else resolve();
    };
    document.addEventListener('musickitloaded', () => finish());
    let poll = null;
    const to = setTimeout(() => finish(new Error('timed out loading ' + CFG.musickitUrl)), 45000);
    const s = document.createElement('script');
    s.src = CFG.musickitUrl;
    s.async = true;
    s.onerror = () => finish(new Error('failed to load ' + CFG.musickitUrl + ' (network?)'));
    s.onload = () => {
      // musickitloaded normally follows; fall back to polling for the API
      let n = 0;
      poll = setInterval(() => {
        if (window.MusicKit && typeof MusicKit.configure === 'function' && ++n > 20) finish();
      }, 100);
    };
    document.head.appendChild(s);
  });
}

async function start() {
  try { await loadMusicKit(); }
  catch (e) { fatal('musickit.js: ' + errMsg(e)); return; }
  log('musickit.js loaded, MusicKit ' + (MusicKit.version || '?'));
  try {
    // Restore MusicKit's saved session (see persistSession) before it reads localStorage.
    try {
      for (const [k, v] of Object.entries(CFG.restore || {}))
        if (localStorage.getItem(k) === null) localStorage.setItem(k, v);
    } catch (e) { log('session restore failed: ' + errMsg(e)); }
    const opts = {developerToken: CFG.token, app: {name: 'amlite', build: CFG.build}, suppressErrorDialog: true,
                  bitrate: CFG.bitrate || QUALITY_BITRATE.high};
    if (CFG.storefront) opts.storefrontId = CFG.storefront;
    const inst = await withTimeout(MusicKit.configure(opts), 45000, 'MusicKit.configure');
    music = inst || MusicKit.getInstance();
    if (!music) throw new Error('MusicKit.configure returned no instance');
    // MusicKit may also guess a bitrate from navigator.connection; the configured one wins.
    if (music.bitrate !== opts.bitrate) music.bitrate = opts.bitrate;
  } catch (e) { fatal('MusicKit.configure failed (developer token invalid?): ' + errMsg(e)); return; }
  // Validate the developer token with one cheap catalog request.
  try {
    const sf = CFG.storefront || music.storefrontId || 'us';
    await withTimeout(music.api.music('/v1/storefronts/' + sf), 30000, 'token check');
  } catch (e) {
    const m = errMsg(e);
    if (/UNAUTHORIZED|401|403|FORBIDDEN|developer token|TOKEN/i.test(m)) {
      fatal('developer token rejected by Apple: ' + m); return;
    }
    ev('error', {message: 'developer token check failed: ' + m, fatal: false});
  }
  wire();
  fade.secs = clampFade(CFG.crossfade) === null ? 6 : clampFade(CFG.crossfade);
  fade.userVol = num(music.volume);
  ev('ready', {authorized: !!music.isAuthorized, storefront: String(music.storefrontId || CFG.storefront || ''),
               version: String(MusicKit.version || ''), quality: qualityName(music.bitrate), crossfade: fade.secs});
  emitVolume(fade.userVol);
  post({internal: 'ready'});
}

new QWebChannel(qt.webChannelTransport, (ch) => {
  bridge = ch.objects.bridge;
  while (outbox.length) bridge.post(outbox.shift());
  start();
});
})();
"""


def session_path():
    return os.path.join(data_dir(), "session.json")


def load_session():
    try:
        with open(session_path()) as f:
            d = json.load(f)
        return {str(k): str(v) for k, v in d.items() if str(k).startswith("music.")} if isinstance(d, dict) else {}
    except (OSError, ValueError):
        return {}


def save_session(items):
    """Write (or, for an empty dict, delete) the saved MusicKit session; 0600."""
    path = session_path()
    if not items:
        try:
            os.unlink(path)
        except OSError:
            pass
        return
    os.makedirs(os.path.dirname(path), exist_ok=True)
    tmp = path + ".tmp"
    fd = os.open(tmp, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump(items, f)
    os.replace(tmp, path)


def build_page_html(token, storefront, qwebchannel_js, restore=None, quality="high",
                    crossfade=CROSSFADE_DEFAULT):
    cfg = {
        "restore": restore or {},
        "bitrate": QUALITY_BITRATE.get(quality, QUALITY_BITRATE["high"]),
        "crossfade": crossfade,
        "token": token,
        "storefront": storefront,
        "build": ENGINE_VERSION,
        # AMLITE_MUSICKIT_URL: test hook (test_engine.py loads a stub MusicKit from a data: URL)
        "musickitUrl": os.environ.get("AMLITE_MUSICKIT_URL") or MUSICKIT_URL,
    }
    cfg_js = json.dumps(cfg).replace("</", "<\\/")
    return (
        '<!DOCTYPE html><html><head><meta charset="utf-8"><title>amlite engine</title>\n'
        "<script>" + qwebchannel_js + "</script>\n"
        "<script>window.__AMLITE_CFG = " + cfg_js + ";</script>\n"
        "<script>" + PAGE_JS + "</script>\n"
        "</head><body></body></html>"
    )


# `engine.py --probe-media`: same flags/env/profile as the real engine, but the
# page only checks Widevine (MediaKeys + a CDM-generated license request) and
# MSE AAC, prints one JSON line and exits. AMLITE_PROBE_AAC=<fragmented mp4>
# additionally plays that file through MSE and checks that time advances.
PROBE_JS = r"""
(async function () {
const CFG = window.__AMLITE_CFG || {};
const r = {secure: window.isSecureContext};
const AAC = 'audio/mp4; codecs="mp4a.40.2"';
function done() {
  new QWebChannel(qt.webChannelTransport, (ch) => ch.objects.bridge.post(
    JSON.stringify({internal: 'probe', result: r})));
}
function timeout(ms, what) { return new Promise((_, rej) => setTimeout(() => rej(new Error(what + ' timed out')), ms)); }
try {
  r.mseAac = MediaSource.isTypeSupported(AAC);
  const acc = await navigator.requestMediaKeySystemAccess('com.widevine.alpha', [{
    initDataTypes: ['cenc'], audioCapabilities: [{contentType: AAC}],
    persistentState: 'optional', distinctiveIdentifier: 'optional'}]);
  const keys = await acc.createMediaKeys();
  r.mediaKeys = true;
  // Widevine PSSH box (system id edef8ba9-...) carrying one 16-byte key id
  const sys = [0xed,0xef,0x8b,0xa9,0x79,0xd6,0x4a,0xce,0xa3,0xc8,0x27,0xdc,0xd5,0x1d,0x21,0xed];
  const data = [0x12, 16].concat(Array.from({length: 16}, (_, i) => i + 1));
  const size = 32 + data.length;
  const box = new Uint8Array([0,0,0,size, 0x70,0x73,0x73,0x68, 0,0,0,0].concat(sys, [0,0,0,data.length], data));
  const sess = keys.createSession('temporary');
  const msg = new Promise((res) => sess.addEventListener('message', (e) => res(e.message.byteLength)));
  await sess.generateRequest('cenc', box);
  r.licenseRequestBytes = await Promise.race([msg, timeout(15000, 'license request')]);
  r.widevine = r.licenseRequestBytes > 0;
} catch (e) { r.error = String(e && e.message || e); }
if (CFG.aac) {
  try {
    const bytes = Uint8Array.from(atob(CFG.aac), (c) => c.charCodeAt(0));
    const a = new Audio();
    const ms = new MediaSource();
    a.src = URL.createObjectURL(ms);
    await new Promise((res) => ms.addEventListener('sourceopen', res, {once: true}));
    const sb = ms.addSourceBuffer(AAC);
    await new Promise((res, rej) => { sb.onupdateend = res; sb.onerror = rej; sb.appendBuffer(bytes); });
    ms.endOfStream();
    await a.play();
    await Promise.race([new Promise((res) => {
      const t = setInterval(() => { if (a.currentTime > 1) { clearInterval(t); res(); } }, 100); }),
      timeout(10000, 'AAC playback')]);
    r.aacPlayback = a.currentTime;
  } catch (e) { r.aacError = String(e && e.message || e); }
}
done();
})();
"""


def build_probe_html(qwebchannel_js):
    cfg = {}
    aac = os.environ.get("AMLITE_PROBE_AAC")
    if aac:
        with open(aac, "rb") as f:
            cfg["aac"] = base64.b64encode(f.read()).decode("ascii")
    return (
        '<!DOCTYPE html><html><head><meta charset="utf-8"><title>amlite probe</title>\n'
        "<script>" + qwebchannel_js + "</script>\n"
        "<script>window.__AMLITE_CFG = " + json.dumps(cfg) + ";</script>\n"
        "<script>" + PROBE_JS + "</script>\n"
        "</head><body></body></html>"
    )


# Chromium switches for the engine. Memory notes (PSS, measured with a loaded
# MusicKit page): see docs/ARCHITECTURE.md "Engine memory".
_BASE_FLAGS = [
    "--autoplay-policy=no-user-gesture-required",
    "--disable-background-timer-throttling",
    "--disable-renderer-backgrounding",
    "--disable-backgrounding-occluded-windows",
    "--disable-spell-checking",
    # amlite has its own MPRIS player (org.mpris.MediaPlayer2.amlite). Without this,
    # Chromium registers a second "chromium.instanceN" player for the engine's media
    # session (no real duration, temp-file artwork) that confuses shell extensions.
    "--disable-features=HardwareMediaKeyHandling,MediaSessionService",
]
_LEAN_FLAGS = [
    # Renderer, network and audio services run as threads of this process instead of
    # zygote + renderer + utility processes (-25 MB PSS: one copy of the touched
    # WebEngineCore pages and allocator/V8 overhead instead of three). Widevine
    # (MediaKeys + license request) and MSE AAC verified with --probe-media.
    # Trade-offs: a renderer crash takes the whole engine down (the Rust side
    # restarts it), no renderer sandbox (page only runs Apple's MusicKit/sign-in),
    # and PAC proxy scripts are unsupported (fixed/system proxies still work).
    "--single-process",
]


def engine_flags(widevine, gpu=False):
    flags = list(_BASE_FLAGS) + ([] if os.environ.get("AMLITE_ENGINE_MULTI") else list(_LEAN_FLAGS))
    if not gpu:
        flags.append("--disable-gpu")
    if widevine:
        flags.insert(0, "--widevine-path=" + widevine)
    return flags


# Environment for the Qt side. With a display present (needed for the login
# popup) Qt would otherwise probe GL/EGL and every Vulkan ICD and load the GTK3
# platform theme, ~60 MB of driver/LLVM/GTK pages for a process that never
# renders anything on the GPU (Chromium runs with --disable-gpu).
_LEAN_ENV = {
    "QT_QUICK_BACKEND": "software",               # popup composited in software
    "QT_WAYLAND_CLIENT_BUFFER_INTEGRATION": "none",  # wl_shm buffers, no EGL
    "VK_ICD_FILENAMES": "/nonexistent/amlite.json",  # Qt probes Vulkan otherwise
    "VK_DRIVER_FILES": "/nonexistent/amlite.json",
    "QT_QPA_PLATFORMTHEME": "gnome",              # built-in theme, no libgtk-3
}


_malloc_trim = None


def _malloc_tune():
    """glibc: at most 2 malloc arenas (Chromium has dozens of threads, each would
    get its own 64 MB arena) and a periodic malloc_trim (see run_real): -10 MB."""
    global _malloc_trim
    try:
        import ctypes

        libc = ctypes.CDLL("libc.so.6")
        libc.mallopt(-8, 2)  # M_ARENA_MAX
        _malloc_trim = libc.malloc_trim
        _malloc_trim.argtypes = [ctypes.c_size_t]
    except (OSError, AttributeError):  # not glibc
        _malloc_trim = None


def setup_engine_env(cfg, environ=None):
    """Put Chromium flags + Qt env into `environ`; must run before Qt is imported.
    Returns the Widevine path (or None)."""
    env = os.environ if environ is None else environ
    widevine = find_widevine(cfg)
    gpu = bool(env.get("AMLITE_ENGINE_GPU"))
    flags = engine_flags(widevine, gpu)
    existing = env.get("QTWEBENGINE_CHROMIUM_FLAGS", "").strip()
    env["QTWEBENGINE_CHROMIUM_FLAGS"] = " ".join(([existing] if existing else []) + flags)
    if not gpu:
        env.update(_LEAN_ENV)  # override the desktop's choices (e.g. a KDE/qt6ct theme)
    if not (env.get("QT_QPA_PLATFORM") or env.get("DISPLAY") or env.get("WAYLAND_DISPLAY")):
        env["QT_QPA_PLATFORM"] = "offscreen"
    return widevine


NO_WEBAUTHN_JS = r"""
(() => {
  try {
    for (const k of ['PublicKeyCredential', 'AuthenticatorAttestationResponse', 'AuthenticatorAssertionResponse'])
      Object.defineProperty(window, k, {value: undefined, configurable: true, writable: true});
    const c = navigator.credentials;
    if (c) {
      const nope = () => Promise.reject(new DOMException('Passkeys are not supported in amlite', 'NotSupportedError'));
      for (const m of ['get', 'create']) Object.defineProperty(c, m, {value: nope, configurable: true});
    }
  } catch (e) {}
})();
"""


def run_real(cfg, token, probe=False, source="config"):
    apple = cfg.get("apple") or {}
    origin = str(apple.get("origin") or DEFAULT_ORIGIN).strip() or DEFAULT_ORIGIN
    if source == "web":
        # The web player's token is only accepted from Apple's own origin.
        origin = WEB_ORIGIN
    storefront = str(apple.get("storefront") or "").strip()

    widevine = setup_engine_env(cfg)
    dlog("chromium flags:", os.environ["QTWEBENGINE_CHROMIUM_FLAGS"])

    _malloc_tune()
    # Qt imports only after the Chromium flags are in the environment.
    from PySide6.QtCore import QCoreApplication, QFile, QIODevice, QObject, Qt, QTimer, QUrl, Signal, Slot
    from PySide6.QtWebChannel import QWebChannel
    from PySide6.QtWebEngineCore import QWebEnginePage, QWebEngineProfile, QWebEngineSettings
    from PySide6.QtWebEngineWidgets import QWebEngineView
    from PySide6.QtWidgets import QApplication

    QCoreApplication.setAttribute(Qt.ApplicationAttribute.AA_ShareOpenGLContexts)
    app = QApplication([sys.argv[0]])
    app.setApplicationName("amlite-engine")
    app.setQuitOnLastWindowClosed(False)

    if not widevine:
        event("error", message="Widevine CDM not found (install Google Chrome or set "
              "[engine].widevine_path); DRM playback will fail", fatal=False)

    prof_dir = os.path.join(data_dir(), "engine-profile")
    os.makedirs(prof_dir, exist_ok=True)
    profile = QWebEngineProfile("amlite", app)
    profile.setPersistentStoragePath(prof_dir)
    profile.setCachePath(os.path.join(cache_dir(), "engine-cache"))
    profile.setPersistentCookiesPolicy(QWebEngineProfile.PersistentCookiesPolicy.ForcePersistentCookies)
    profile.setHttpCacheType(QWebEngineProfile.HttpCacheType.DiskHttpCache)
    profile.setHttpCacheMaximumSize(32 * 1024 * 1024)
    profile.setSpellCheckEnabled(False)
    # Present as plain Chrome; Apple's sign-in page is picky about unknown browsers.
    profile.setHttpUserAgent(re.sub(r"\s*QtWebEngine/\S+", "", profile.httpUserAgent()))
    # QtWebEngine exposes WebAuthn, but its availability checks never settle. Apple's
    # sign-in awaits them before wiring up the password flow, so it hangs after the
    # e-mail step. Hide passkeys in every frame: Apple then uses the password flow.
    from PySide6.QtWebEngineCore import QWebEngineScript
    no_webauthn = QWebEngineScript()
    no_webauthn.setName("amlite-no-webauthn")
    no_webauthn.setInjectionPoint(QWebEngineScript.InjectionPoint.DocumentCreation)
    no_webauthn.setWorldId(QWebEngineScript.ScriptWorldId.MainWorld)
    no_webauthn.setRunsOnSubFrames(True)
    no_webauthn.setSourceCode(NO_WEBAUTHN_JS)
    profile.scripts().insert(no_webauthn)
    st = profile.settings()
    A = QWebEngineSettings.WebAttribute
    st.setAttribute(A.PlaybackRequiresUserGesture, False)
    st.setAttribute(A.JavascriptCanOpenWindows, True)
    st.setAttribute(A.LocalStorageEnabled, True)
    st.setAttribute(A.PluginsEnabled, False)
    st.setAttribute(A.ScrollAnimatorEnabled, False)
    st.setAttribute(A.JavascriptCanAccessClipboard, False)
    st.setAttribute(A.ErrorPageEnabled, False)
    off = ["PdfViewerEnabled", "AutoLoadIconsForPage", "TouchIconsEnabled", "DnsPrefetchEnabled"]
    if os.environ.get("AMLITE_ENGINE_NO_WEBGL"):  # experiment knob
        off += ["WebGLEnabled", "Accelerated2dCanvasEnabled"]
    for attr in off:
        if hasattr(A, attr):
            st.setAttribute(getattr(A, attr), False)

    qf = QFile(":/qtwebchannel/qwebchannel.js")
    if not qf.open(QIODevice.OpenModeFlag.ReadOnly):
        return run_failed("qwebchannel.js resource missing from QtWebChannel")
    qwc_js = bytes(qf.readAll()).decode("utf-8")
    qf.close()

    class State:
        js_ready = False
        fatal = None
        pending = []
        popups = []
        opener_view = None
        quitting = False

    S = State()

    def set_fatal(msg):
        if S.fatal is not None:
            return
        S.fatal = msg
        elog("fatal:", msg)
        if source == "web" and "developer token" in msg:
            # Apple rotated the web player's token: drop it so the next sign-in fetches a fresh one.
            forget_web_token()
            event("error", message="Apple Music sign-in expired, please sign in again",
                  fatal=True, code="token_rejected")
            return
        event("error", message=msg, fatal=True)
        pend, S.pending = S.pending, []
        for r in pend:
            respond_err(r["id"], msg)

    def do_quit(rid=None):
        if rid is not None:
            respond_ok(rid)
        if S.quitting:  # "quit" is followed by stdin EOF: don't cut the stop short
            return
        S.quitting = True
        if S.js_ready and S.fatal is None:
            page.runJavaScript("window.__amlite_shutdown()")
            QTimer.singleShot(2500, app.quit)  # in case the page never answers
        else:
            QTimer.singleShot(0, app.quit)

    # -- popups (Apple ID login) ---------------------------------------
    def close_popups():
        for v in list(S.popups):
            v.close()

    class PopupView(QWebEngineView):
        def closeEvent(self, e):
            if self in S.popups:
                S.popups.remove(self)
            pg = self.page()
            super().closeEvent(e)
            # destroying the page makes window.closed true for MusicKit's opener
            if pg is not None:
                pg.deleteLater()
            self.deleteLater()

    class PopupPage(QWebEnginePage):
        def createWindow(self, _type):
            return open_popup()

        def javaScriptConsoleMessage(self, level, msg, line, src):
            dlog("popup console[%s] %s:%s:" % (int(level.value) if hasattr(level, "value") else level, (src or "")[:200], line), msg[:300])

    def open_popup():
        view = PopupView()
        pg = PopupPage(profile, view)
        view.setPage(pg)
        view.setWindowTitle("Sign in to Apple Music — amlite")
        view.resize(500, 720)
        pg.windowCloseRequested.connect(view.close)
        pg.loadFinished.connect(lambda ok, pg=pg: event(
            "log", message="login page %s: %s" % ("loaded" if ok else "failed", pg.url().host())))
        S.popups.append(view)
        if os.environ.get("AMLITE_DEBUG"):
            pg.urlChanged.connect(lambda u: elog("popup url:", u.host() + u.path()))
        shot = os.environ.get("AMLITE_POPUP_SHOT")
        if shot:  # debug: save what the login window actually renders
            for i, ms in enumerate((5000, 12000, 25000)):
                QTimer.singleShot(ms, lambda i=i, v=view: v.grab().save("%s-%d.png" % (shot, i)))
            js = ("JSON.stringify({url: location.host + location.pathname, text: document.body ? document.body.innerText.slice(0, 160) : null,"
                  " els: document.querySelectorAll('*').length, iframes: [...document.querySelectorAll('iframe')].map(f => [f.src.slice(0, 60), f.offsetWidth, f.offsetHeight, getComputedStyle(f).visibility]),"
                  " vis: document.body && getComputedStyle(document.body).visibility, opacity: document.body && getComputedStyle(document.body).opacity, opener: !!window.opener})")
            QTimer.singleShot(12000, lambda p=pg: p.runJavaScript(js, 0, lambda r: elog("popup dom:", r)))
        script = os.environ.get("AMLITE_POPUP_SCRIPT")
        if script:  # debug: drive the login page (e.g. type a test address) after it settles
            with open(script) as f:
                src = f.read()
            QTimer.singleShot(14000, lambda p=pg: p.runJavaScript(src, 0, lambda r: elog("popup script:", r)))
        view.show()
        view.raise_()
        event("log", message="login window opened")
        return pg

    class EnginePage(QWebEnginePage):
        def createWindow(self, _type):
            return open_popup()

        def javaScriptConsoleMessage(self, level, msg, line, src):
            dlog("console:", msg, "(%s:%s)" % (src, line))

    # -- bridge ----------------------------------------------------------
    class Bridge(QObject):
        @Slot(str)
        def post(self, s):
            try:
                obj = json.loads(s)
            except Exception:
                elog("bad message from page:", s[:200])
                return
            internal = obj.get("internal") if isinstance(obj, dict) else None
            if internal == "ready":
                S.js_ready = True
                pend, S.pending = S.pending, []
                for r in pend:
                    forward(r)
            elif internal == "fatal":
                set_fatal(obj.get("message") or "engine failure")
            elif internal == "probe":
                send(obj.get("result"))
                do_quit()
            elif internal == "persist":
                items = obj.get("items") or {}
                try:
                    save_session({str(k): str(v) for k, v in items.items()})
                except Exception as e:
                    elog("cannot save session:", e)
            elif internal == "stopped":
                QTimer.singleShot(200, app.quit)  # let the stop requests leave
            elif internal == "authDone":
                QTimer.singleShot(300, close_popups)
            elif internal is None:
                send(obj)

    page = EnginePage(profile, None)
    page.setVisible(True)  # document.visibilityState = visible; no window is created
    bridge = Bridge()
    channel = QWebChannel(page)
    channel.registerObject("bridge", bridge)
    page.setWebChannel(channel)

    def ensure_opener_view():
        # Chromium sizes a window.open() popup from its opener's view; with a viewless
        # (windowless) opener the popup gets a 0x0 viewport and Apple's sign-in iframe
        # renders blank. A never-shown 1x1 view fixes it without showing anything.
        if S.opener_view is None:
            S.opener_view = QWebEngineView()
            S.opener_view.setPage(page)
            S.opener_view.resize(1, 1)
            page.setVisible(True)

    def forward(req):
        if req.get("cmd") == "authorize":
            ensure_opener_view()
        page.runJavaScript("window.__amlite_cmd(%s)" % json.dumps(req))

    def on_load(ok):
        if not ok:
            set_fatal("engine page failed to load")

    def on_crash(status, code):
        set_fatal("web renderer process terminated (%s, exit %s)" % (status, code))

    page.loadFinished.connect(on_load)
    page.renderProcessTerminated.connect(on_crash)

    # -- stdin -------------------------------------------------------------
    class StdinRelay(QObject):
        line = Signal(str)
        eof = Signal()

    relay = StdinRelay()

    def on_line(line):
        req, err = parse_request(line)
        if err:
            event("error", message=err, fatal=False)
            return
        cmd = req["cmd"]
        if cmd == "quit":
            do_quit(req["id"])
        elif cmd is None:
            respond_err(req["id"], "missing cmd")
        elif S.fatal is not None:
            respond_err(req["id"], S.fatal)
        elif not S.js_ready:
            S.pending.append(req)
        else:
            forward(req)

    relay.line.connect(on_line)
    relay.eof.connect(lambda: do_quit())
    start_stdin_thread(relay.line.emit, relay.eof.emit)

    def on_signal(*_):
        do_quit()

    signal.signal(signal.SIGINT, on_signal)
    signal.signal(signal.SIGTERM, on_signal)
    tick = QTimer()
    tick.timeout.connect(lambda: None)  # let Python run signal handlers
    tick.start(300)
    trim = QTimer()
    if _malloc_trim is not None:
        # give freed heap pages back to the kernel (glibc keeps them otherwise)
        trim.timeout.connect(lambda: _malloc_trim(0))
        trim.start(30000)

    if probe:
        page.setHtml(build_probe_html(qwc_js), QUrl(origin))
        QTimer.singleShot(60000, lambda: (send({"error": "probe timed out"}), do_quit()))
    else:
        page.setHtml(build_page_html(token, storefront, qwc_js, load_session(),
                                    playback_quality(cfg), playback_crossfade(cfg)), QUrl(origin))
    rc = app.exec()

    # orderly teardown: pages before profile
    import shiboken6

    for v in list(S.popups):
        shiboken6.delete(v)
    if S.opener_view is not None:
        shiboken6.delete(S.opener_view)
    from PySide6.QtCore import QEventLoop

    def pump(ms):
        # Let Chromium's storage threads commit (localStorage/cookies are written lazily).
        loop = QEventLoop()
        QTimer.singleShot(ms, loop.quit)
        loop.exec()

    page.setWebChannel(None)
    shiboken6.delete(page)
    pump(400)
    shiboken6.delete(profile)
    pump(400)
    return rc


# --------------------------------------------------------------------------
# mock engine
# --------------------------------------------------------------------------

_ADJ = ["Neon", "Silver", "Midnight", "Paper", "Golden", "Hollow", "Electric", "Quiet",
        "Velvet", "Burning", "Distant", "Crystal", "Wild", "Lonely", "Static", "Northern"]
_NOUN = ["Hearts", "Rivers", "Signals", "Gardens", "Echoes", "Satellites", "Mornings",
         "Cities", "Tides", "Lanterns", "Ghosts", "Highways", "Summers", "Mirrors", "Waves"]
_LYRIC = ["I hear the {n} calling out my name", "we were {a} under the {n}",
          "hold on, hold on to the {n}", "every {n} turns {a} tonight",
          "and the {n} never sleep", "take me where the {n} are {a}",
          "oh-oh, oh-oh", "running through the {a} {n}", "you and me and the {n}",
          "nothing stays {a} forever", "light it up, light it up",
          "I was {a}, I was {a}", "counting {n} in the dark"]

_ARTISTS = [
    ("1600000001", "The Paper Satellites", ["Alternative", "Indie Rock"]),
    ("1600000002", "Luna Vey", ["Pop"]),
    ("1600000003", "Kofi & The Tides", ["R&B/Soul"]),
    ("1600000004", "Night Arcade", ["Electronic", "Synthwave"]),
    ("1600000005", "Mara Okonkwo", ["Singer/Songwriter", "Folk"]),
    ("1600000006", "Static Garden", ["Alternative", "Shoegaze"]),
    ("1600000007", "DJ Ember", ["Dance", "Electronic"]),
]
# Mock genre tree, Apple-style ids (34 = "Music", the root).
_GENRES = [  # (id, name, parentId)
    ("34", "Music", None), ("14", "Pop", "34"), ("20", "Alternative", "34"), ("15", "R&B/Soul", "34"),
    ("7", "Electronic", "34"), ("17", "Dance", "34"), ("10", "Singer/Songwriter", "34"),
    ("1289", "Folk", "34"), ("1004", "Indie Rock", "20"), ("1238", "Shoegaze", "20"),
    ("1239", "Synthwave", "7"),
]
# Extra Apple-curated catalog playlists: (name, playlistType, genres to draw tracks from, short text)
_EDITORIAL = [
    ("Pop Mock Party", "editorial", ["Pop", "Dance"], "The biggest mock pop bangers, all night long."),
    ("Alt Mock Daily", "editorial", ["Alternative"], "Today's essential alternative, updated daily."),
    ("R&B Mock Now", "editorial", ["R&B/Soul"], "The newest R&B and soul, front and center."),
    ("Synthwave Nights", "editorial", ["Synthwave", "Electronic"], "Neon-soaked synths for late drives."),
    ("Coffeehouse Acoustic", "editorial", ["Singer/Songwriter", "Folk"], "Warm, unplugged songs to sip to."),
    ("Shoegaze Dreams", "editorial", ["Shoegaze", "Alternative"], "Walls of guitar, hazy vocals."),
    ("Dance XL Mock", "editorial", ["Dance", "Electronic"], "Peak-time club energy."),
    ("Pure Focus", "editorial", None, "Stay in the zone with steady, unobtrusive tracks."),
    ("Top 25: Mockville", "chart", None, "The 25 most-played songs in Mockville right now."),
    ("Top 100: Global Mock", "chart", None, "The 100 most-played songs around the mock world."),
]
_COLORS = ["1e3a8a", "7c2d12", "065f46", "581c87", "831843", "334155", "854d0e", "0f766e",
           "9f1239", "3730a3", "166534", "92400e", "4c1d95", "155e75"]


class MockLibrary:
    def __init__(self, sf="us"):
        self.sf = sf
        rnd = random.Random(1234)
        self.artists = {}
        self.albums = {}
        self.songs = {}
        self.album_tracks = {}
        self.artist_albums = {}
        self.popularity = {}
        song_n = 0
        for ai, (arid, aname, genres) in enumerate(_ARTISTS):
            self.artists[arid] = {"id": arid, "name": aname, "genres": genres}
            self.artist_albums[arid] = []
            for k in range(2):
                alid = "17%08d" % (ai * 10 + k + 1)
                title = "%s %s" % (rnd.choice(_ADJ), rnd.choice(_NOUN))
                year = 2014 + rnd.randrange(12)
                color = _COLORS[(ai * 2 + k) % len(_COLORS)]
                n_tracks = rnd.randrange(6, 11)
                self.albums[alid] = {"id": alid, "name": title, "artistId": arid, "artist": aname,
                                     "genres": genres, "year": year, "color": color,
                                     "single": False}
                self.artist_albums[arid].append(alid)
                tracks = []
                for t in range(n_tracks):
                    song_n += 1
                    sid = "18%08d" % song_n
                    name = "%s %s" % (rnd.choice(_ADJ), rnd.choice(_NOUN))
                    if rnd.random() < 0.15:
                        name += " (feat. %s)" % rnd.choice(_ARTISTS)[1]
                    self.songs[sid] = {
                        "id": sid, "name": name, "artistId": arid, "artist": aname,
                        "albumId": alid, "album": title, "genres": genres,
                        "durationMs": rnd.randrange(150, 300) * 1000 + rnd.randrange(1000),
                        "isrc": "USAM1%02d%05d" % (year % 100, song_n), "track": t + 1,
                        "year": year, "color": color, "hasLyrics": rnd.random() < 0.85,
                    }
                    self.popularity[sid] = rnd.random()
                    tracks.append(sid)
                self.album_tracks[alid] = tracks
        all_ids = list(self.songs)
        # library: ~60% of songs, all albums those belong to
        self.lib_song_ids = [s for s in all_ids if rnd.random() < 0.6]
        self.lib_album_ids = sorted({self.songs[s]["albumId"] for s in self.lib_song_ids})
        self.library_playlists = {}
        for i, name in enumerate(["Late Night Drive", "Focus", "Gym Mix", "Sunday Morning"]):
            pid = "p.Mock%04d" % (i + 1)
            self.library_playlists[pid] = {"id": pid, "name": name,
                                           "tracks": rnd.sample(all_ids, rnd.randrange(8, 16)),
                                           "color": _COLORS[(i + 5) % len(_COLORS)]}
        self.catalog_playlists = {}
        for i, (name, ptype, short) in enumerate([
                ("Today's Mock Hits", "editorial", "The hottest mock songs of the moment."),
                ("Indie Essentials", "editorial", "The indie songs everyone should know."),
                ("Chill Electronic", "editorial", "Downtempo beats and mellow synths."),
                ("Made For You: Discovery Mix", "personal-mix", "New music picked just for you, updated every Friday.")]):
            pid = "pl.mock%010d" % (i + 1)
            self.catalog_playlists[pid] = {"id": pid, "name": name, "curator": "Apple Music",
                                           "type": ptype, "short": short,
                                           "tracks": rnd.sample(all_ids, 20),
                                           "color": _COLORS[(i + 9) % len(_COLORS)]}
        self.stations = {"ra.mock-1": "Mock Radio", "ra.mock-2": "Synth Station"}
        self.recent = rnd.sample(all_ids, 15)
        # Everything below uses its own RNG so the data above stays as it always was.
        rnd2 = random.Random(5678)
        self.genres = {gid: {"id": gid, "name": n, "parentId": par} for gid, n, par in _GENRES}
        by_pop = sorted(all_ids, key=lambda x: -self.popularity[x])
        for j, (name, ptype, gnames, short) in enumerate(_EDITORIAL):
            pid = "pl.mock%010d" % (len(self.catalog_playlists) + 1)
            if ptype == "chart":
                tracks = by_pop[:25 if "25" in name else 100]
                ptype = "editorial"
            else:
                pool = [x for x in all_ids if not gnames or set(gnames) & set(self.songs[x]["genres"])]
                tracks = rnd2.sample(pool, min(len(pool), rnd2.randrange(15, 26)))
            self.catalog_playlists[pid] = {"id": pid, "name": name, "curator": "Apple Music",
                                           "type": ptype, "short": short, "tracks": tracks,
                                           "chart": name.startswith("Top "),
                                           "color": _COLORS[(j + 3) % len(_COLORS)]}
        self.playlist_popularity = {p: rnd2.random() for p in self.catalog_playlists}
        # Artist pages, radio, personal mixes: a third RNG, so everything above is unchanged.
        rnd3 = random.Random(9012)
        single_n = 0
        for ai, (arid, aname, genres) in enumerate(_ARTISTS):
            for k in range(1 + ai % 2):  # 1-2 recent singles per artist, each one new song
                single_n += 1
                alid, sid = "1790%06d" % single_n, "1890%06d" % single_n
                name = "%s %s" % (rnd3.choice(_ADJ), rnd3.choice(_NOUN))
                date = "2026-%02d-%02d" % (rnd3.randrange(1, 12), rnd3.randrange(1, 28))
                color = _COLORS[(ai * 3 + k + 7) % len(_COLORS)]
                title = name + " - Single"
                self.albums[alid] = {"id": alid, "name": title, "artistId": arid, "artist": aname,
                                     "genres": genres, "year": 2026, "date": date, "color": color, "single": True}
                self.songs[sid] = {"id": sid, "name": name, "artistId": arid, "artist": aname,
                                   "albumId": alid, "album": title, "genres": genres,
                                   "durationMs": rnd3.randrange(150, 260) * 1000 + rnd3.randrange(1000),
                                   "isrc": "USAM126%05d" % (900 + single_n), "track": 1, "year": 2026,
                                   "date": date, "color": color, "hasLyrics": True}
                self.popularity[sid] = rnd3.random()
                self.album_tracks[alid] = [sid]
                self.artist_albums[arid].append(alid)
        # personal mixes ("Made for You"), Apple-curated like the Discovery Mix above
        lib_pool = list(self.lib_song_ids)
        newest = sorted(self.songs, key=lambda x: (self.songs[x].get("date") or "%d" % self.songs[x]["year"]),
                        reverse=True)

        def by_genres(names):
            return [x for x in self.songs if set(names) & set(self.songs[x]["genres"])]

        for j, (name, short, pool, n) in enumerate([
                ("Favorites Mix", "The songs you can't stop playing, updated every Wednesday.", lib_pool, 25),
                ("New Music Mix", "Fresh releases picked for you, updated every Friday.", newest[:30], 25),
                ("Chill Mix", "Mellow songs for winding down, updated every Sunday.",
                 by_genres(["Singer/Songwriter", "Folk", "Shoegaze", "Synthwave"]), 20),
                ("Get Up! Mix", "Upbeat songs to get you going, updated every Monday.",
                 by_genres(["Dance", "Pop", "Electronic"]), 20)]):
            pid = "pl.mock%010d" % (len(self.catalog_playlists) + 1)
            self.catalog_playlists[pid] = {"id": pid, "name": name, "curator": "Apple Music",
                                           "type": "personal-mix", "short": short,
                                           "tracks": rnd3.sample(pool, min(n, len(pool))),
                                           "color": _COLORS[(j + 11) % len(_COLORS)]}
            self.playlist_popularity[pid] = rnd3.random()
        self.personal_mixes = [p for p, v in self.catalog_playlists.items() if v["type"] == "personal-mix"]
        # radio: rid -> {name, live, genres (None = any), short, personal}
        self.station_meta = {
            "ra.mock-1": {"name": "Mock Radio", "genres": None, "short": "A little of everything."},
            "ra.mock-2": {"name": "Synth Station", "genres": ["Synthwave", "Electronic"],
                          "short": "Analog dreams and neon nights."},
            "ra.mock-live-1": {"name": "Mock 1", "live": True, "genres": None,
                               "short": "The new music that matters, live."},
            "ra.mock-live-2": {"name": "Mock Hits", "live": True, "genres": ["Pop", "Dance"],
                               "short": "Songs you know and love, live."},
            "ra.mock-live-3": {"name": "Mock Chill", "live": True, "genres": ["Singer/Songwriter", "Folk"],
                               "short": "Laid-back sounds, live around the clock."},
            "ra.u-mock-personal": {"name": "My Station", "genres": None, "personal": True,
                                   "short": "Music based on what you play."},
        }
        self.station_genres = {}  # station-genre id -> {name, stations: [rid]}
        for gi, (gname, genres) in enumerate([("Pop", ["Pop"]), ("Alternative", ["Alternative", "Indie Rock", "Shoegaze"]),
                                              ("Electronic", ["Electronic", "Synthwave", "Dance"]),
                                              ("R&B", ["R&B/Soul"]), ("Singer/Songwriter", ["Singer/Songwriter", "Folk"])]):
            sgid = "51%08d" % (gi + 1)
            rids = []
            for si, fmt in enumerate(["%s Hits", "Pure %s", "%s Chill"]):
                rid = "ra.mock-g%d-%d" % (gi + 1, si + 1)
                self.station_meta[rid] = {"name": fmt % gname, "genres": genres,
                                          "short": "%s stations, picked by our mock editors." % gname}
                rids.append(rid)
            self.station_genres[sgid] = {"name": gname, "stations": rids}
        self.stations = {rid: m["name"] for rid, m in self.station_meta.items()}
        # library writes / ratings / recently played containers (mutable state)
        self.ratings = {}  # (type, id) -> 1 | -1
        self.added_order = []  # ("albums"|"library-playlists", id), most recent first
        self.recent_containers = [("albums", a) for a in list(self.albums)[2:5]] + \
            [("playlists", p) for p in list(self.catalog_playlists)[:2]] + [("stations", "ra.mock-2")] + \
            [("library-playlists", p) for p in list(self.library_playlists)[:1]]

    # ---- resource builders ----
    def art(self, color, label, w=3000):
        txt = re.sub(r"[^A-Za-z0-9]+", "+", label).strip("+")[:24] or "amlite"
        return {"width": w, "height": w,
                "url": "https://placehold.co/{w}x{h}/%s/ffffff/png?text=%s" % (color, txt),
                "bgColor": color, "textColor1": "ffffff", "textColor2": "e5e5e5",
                "textColor3": "d4d4d4", "textColor4": "c4c4c4"}

    def song_res(self, sid, with_rel=True):
        s = self.songs[sid]
        url = "https://music.apple.com/%s/album/%s/%s?i=%s" % (
            self.sf, re.sub(r"\W+", "-", s["album"].lower()).strip("-"), s["albumId"], sid)
        r = {
            "id": sid, "type": "songs", "href": "/v1/catalog/%s/songs/%s" % (self.sf, sid),
            "attributes": {
                "name": s["name"], "artistName": s["artist"], "albumName": s["album"],
                "artwork": self.art(s["color"], s["album"]),
                "durationInMillis": s["durationMs"], "isrc": s["isrc"],
                "genreNames": s["genres"] + ["Music"], "trackNumber": s["track"],
                "discNumber": 1, "releaseDate": s.get("date") or "%d-06-01" % s["year"],
                "composerName": s["artist"], "url": url, "hasLyrics": s["hasLyrics"],
                "hasTimeSyncedLyrics": s["hasLyrics"], "isAppleDigitalMaster": True,
                "audioTraits": ["lossless", "lossy-stereo"],
                "playParams": {"id": sid, "kind": "song"},
                "previews": [{"url": "https://audio-ssl.itunes.apple.com/mock/%s.m4a" % sid}],
            },
        }
        if with_rel:
            r["relationships"] = {
                "artists": {"href": "/v1/catalog/%s/songs/%s/artists" % (self.sf, sid),
                            "data": [{"id": s["artistId"], "type": "artists",
                                      "href": "/v1/catalog/%s/artists/%s" % (self.sf, s["artistId"])}]},
                "albums": {"href": "/v1/catalog/%s/songs/%s/albums" % (self.sf, sid),
                           "data": [{"id": s["albumId"], "type": "albums",
                                     "href": "/v1/catalog/%s/albums/%s" % (self.sf, s["albumId"])}]},
            }
        return r

    def lib_song_res(self, sid):
        s = self.songs[sid]
        lid = "i.%s" % sid
        return {
            "id": lid, "type": "library-songs", "href": "/v1/me/library/songs/%s" % lid,
            "attributes": {
                "name": s["name"], "artistName": s["artist"], "albumName": s["album"],
                "artwork": self.art(s["color"], s["album"], 1200),
                "durationInMillis": s["durationMs"], "genreNames": s["genres"],
                "trackNumber": s["track"], "discNumber": 1, "releaseDate": "%d-06-01" % s["year"],
                "hasLyrics": s["hasLyrics"], "dateAdded": "2025-03-14T12:00:00Z",
                "playParams": {"id": lid, "kind": "song", "isLibrary": True, "reporting": True,
                               "catalogId": sid, "reportingId": sid},
            },
        }

    def album_res(self, alid, tracks=False):
        a = self.albums[alid]
        r = {
            "id": alid, "type": "albums", "href": "/v1/catalog/%s/albums/%s" % (self.sf, alid),
            "attributes": {
                "name": a["name"], "artistName": a["artist"], "artwork": self.art(a["color"], a["name"]),
                "genreNames": a["genres"] + ["Music"], "releaseDate": a.get("date") or "%d-06-01" % a["year"],
                "trackCount": len(self.album_tracks[alid]), "isSingle": a["single"], "isComplete": True,
                "isCompilation": False, "recordLabel": "Mock Records",
                "copyright": "℗ %d Mock Records" % a["year"], "upc": "00%010d" % int(alid[2:]),
                "url": "https://music.apple.com/%s/album/%s" % (self.sf, alid),
                "playParams": {"id": alid, "kind": "album"},
                "editorialNotes": {"short": "A mock album by %s." % a["artist"]},
            },
        }
        if tracks:
            r["relationships"] = {
                "tracks": {"href": "/v1/catalog/%s/albums/%s/tracks" % (self.sf, alid),
                           "data": [self.song_res(s) for s in self.album_tracks[alid]]},
                "artists": {"href": "/v1/catalog/%s/albums/%s/artists" % (self.sf, alid),
                            "data": [{"id": a["artistId"], "type": "artists",
                                      "href": "/v1/catalog/%s/artists/%s" % (self.sf, a["artistId"])}]},
            }
        return r

    def lib_album_res(self, alid):
        a = self.albums[alid]
        lid = "l.%s" % alid
        return {"id": lid, "type": "library-albums", "href": "/v1/me/library/albums/%s" % lid,
                "attributes": {"name": a["name"], "artistName": a["artist"],
                               "artwork": self.art(a["color"], a["name"], 1200),
                               "genreNames": a["genres"], "releaseDate": "%d-06-01" % a["year"],
                               "trackCount": len(self.album_tracks[alid]),
                               "dateAdded": "2025-03-14T12:00:00Z",
                               "playParams": {"id": lid, "kind": "album", "isLibrary": True}}}

    def artist_res(self, arid):
        a = self.artists[arid]
        n_alb = sum(1 for x in self.artist_albums[arid] if not self.albums[x]["single"])
        return {"id": arid, "type": "artists", "href": "/v1/catalog/%s/artists/%s" % (self.sf, arid),
                "attributes": {"name": a["name"], "genreNames": a["genres"],
                               "artwork": self.art("27272a", a["name"], 2400),
                               "editorialNotes": {"short": "%s makes mock %s music, %d albums and counting."
                                                  % (a["name"], a["genres"][0].lower(), n_alb)},
                               "url": "https://music.apple.com/%s/artist/%s" % (self.sf, arid)},
                "relationships": {"albums": {"href": "/v1/catalog/%s/artists/%s/albums" % (self.sf, arid),
                                             "data": [{"id": x, "type": "albums"} for x in self.artist_albums[arid]]}}}

    def playlist_res(self, pid, tracks=False):
        p = self.catalog_playlists[pid]
        slug = re.sub(r"\W+", "-", p["name"].lower()).strip("-")
        standard = "%s Mock playlist curated by the Apple Music editors, %d songs." % (p["short"], len(p["tracks"]))
        r = {"id": pid, "type": "playlists", "href": "/v1/catalog/%s/playlists/%s" % (self.sf, pid),
             "attributes": {"name": p["name"], "curatorName": p["curator"], "playlistType": p["type"],
                            "isChart": bool(p.get("chart")), "hasCollaboration": False,
                            "artwork": self.art(p["color"], p["name"], 1080),
                            "description": {"standard": standard, "short": p["short"]},
                            "editorialNotes": {"name": p["name"], "short": p["short"], "standard": standard},
                            "lastModifiedDate": "2026-12-01T08:00:00Z",
                            "url": "https://music.apple.com/%s/playlist/%s/%s" % (self.sf, slug, pid),
                            "playParams": {"id": pid, "kind": "playlist", "versionHash": "mock%x" % len(p["tracks"])}}}
        if tracks:
            r["relationships"] = {
                "tracks": {"href": "/v1/catalog/%s/playlists/%s/tracks" % (self.sf, pid),
                           "data": [self.song_res(s) for s in p["tracks"]]},
                "curator": {"href": "/v1/catalog/%s/playlists/%s/curator" % (self.sf, pid),
                            "data": [{"id": "976439548", "type": "apple-curators",
                                      "href": "/v1/catalog/%s/apple-curators/976439548" % self.sf}]},
            }
        return r

    def genre_res(self, gid):
        g = self.genres[gid]
        a = {"name": g["name"], "chartLabel": re.sub(r"\W+", "-", g["name"].lower())}
        if g["parentId"]:
            a["parentId"] = g["parentId"]
            a["parentName"] = self.genres[g["parentId"]]["name"]
        return {"id": gid, "type": "genres", "href": "/v1/catalog/%s/genres/%s" % (self.sf, gid), "attributes": a}

    def genre_names(self, gid):
        """Names of a genre and its sub-genres; None = all (no genre / the "Music" root)."""
        if not gid or gid == "34":
            return None
        if gid not in self.genres:
            raise ApiError("400 Bad Request: unknown genre %s" % gid)
        return {g["name"] for g in self.genres.values() if g["id"] == gid or g["parentId"] == gid}

    def lib_playlist_res(self, pid):
        p = self.library_playlists[pid]
        pp = {"id": pid, "kind": "playlist", "isLibrary": True}
        if p.get("catalogId"):
            pp["globalId"] = p["catalogId"]
        return {"id": pid, "type": "library-playlists", "href": "/v1/me/library/playlists/%s" % pid,
                "attributes": {"name": p["name"], "canEdit": not p.get("catalogId"), "isPublic": False,
                               "hasCatalog": bool(p.get("catalogId")),
                               "description": {"standard": p.get("description", "My mock playlist")},
                               "artwork": self.art(p["color"], p["name"], 1080),
                               "dateAdded": "2025-01-02T10:00:00Z", "lastModifiedDate": "2026-11-30T10:00:00Z",
                               "playParams": pp}}

    def station_info(self, rid):
        """Station metadata for curated/live/genre/personal stations and the dynamic
        `ra.<songId>` (song station) / `ra.<artistId>` (artist station) ids; None if unknown."""
        rid = str(rid)
        if rid in self.station_meta:
            return self.station_meta[rid]
        x = rid[3:] if rid.startswith("ra.") else None
        if x in self.artists:
            a = self.artists[x]
            return {"name": "%s Station" % a["name"], "genres": a["genres"], "artistId": x,
                    "short": "Songs by %s and artists like them." % a["name"]}
        sid = self.to_catalog_song(x) if x else None
        if sid:
            s = self.songs[sid]
            return {"name": "%s Station" % s["name"], "genres": s["genres"], "songId": sid,
                    "short": "Inspired by %s by %s." % (s["name"], s["artist"])}
        return None

    def station_res(self, rid):
        m = self.station_info(rid)
        if m is None:
            raise KeyError(rid)
        live = bool(m.get("live"))
        attrs = {"name": m["name"], "isLive": live, "artwork": self.art("0f172a" if not live else "b91c1c", m["name"], 1080),
                 "editorialNotes": {"name": m["name"], "short": m["short"], "tagline": m["short"]},
                 "playParams": {"id": rid, "kind": "radioStation", "format": "stream", "stationHash": "mock",
                                "hasDrm": live},
                 "mediaKind": "audio", "isPersonalized": bool(m.get("personal")),
                 "url": "https://music.apple.com/%s/station/%s" % (self.sf, rid)}
        if live:
            attrs["stationProviderName"] = "Mock Music"
        return {"id": rid, "type": "stations", "href": "/v1/catalog/%s/stations/%s" % (self.sf, rid), "attributes": attrs}

    def container_res(self, kind, cid):
        """Resource for a recently-played / recently-added container."""
        if kind == "albums":
            return self.album_res(cid)
        if kind == "playlists":
            return self.playlist_res(cid)
        if kind == "stations":
            return self.station_res(cid)
        if kind == "library-albums":
            return self.lib_album_res(cid[2:] if cid.startswith("l.") else cid)
        return self.lib_playlist_res(cid)

    def played(self, kind, cid):
        """Remember a container that started playing (for /v1/me/recent/played)."""
        key = (kind, cid)
        if key in self.recent_containers:
            self.recent_containers.remove(key)
        self.recent_containers.insert(0, key)
        del self.recent_containers[30:]

    def lyrics_ttml(self, sid):
        s = self.songs[sid]
        rnd = random.Random(sid)
        dur = s["durationMs"] / 1000.0

        def ts(x):
            m, sec = divmod(x, 60)
            return "%d:%06.3f" % (m, sec) if m else "%.3f" % sec

        lines, t = [], 8.0 + rnd.random() * 6
        while t < dur - 8:
            ln = rnd.uniform(2.5, 5.5)
            txt = rnd.choice(_LYRIC).format(a=rnd.choice(_ADJ).lower(), n=rnd.choice(_NOUN).lower())
            txt = txt[0].upper() + txt[1:]
            lines.append((t, t + ln, txt))
            t += ln + (rnd.uniform(4, 10) if rnd.random() < 0.1 else rnd.uniform(0, 0.6))
        divs, cur = [], []
        for i, ln in enumerate(lines):
            cur.append(ln)
            if len(cur) == 4 or i == len(lines) - 1:
                ps = "".join(
                    '<p begin="%s" end="%s" itunes:key="L%d" ttm:agent="v1">%s</p>'
                    % (ts(b), ts(e), i, txt.replace("&", "&amp;").replace("<", "&lt;"))
                    for (b, e, txt) in cur)
                divs.append('<div begin="%s" end="%s" itunes:songPart="Verse">%s</div>'
                            % (ts(cur[0][0]), ts(cur[-1][1]), ps))
                cur = []
        return ('<tt xmlns="http://www.w3.org/ns/ttml" xmlns:itunes="http://music.apple.com/lyric-ttml-internal" '
                'xmlns:ttm="http://www.w3.org/ns/ttml#metadata" itunes:timing="Line" xml:lang="en">'
                '<head><metadata><ttm:agent type="person" xml:id="v1"/>'
                '<iTunesMetadata xmlns="http://music.apple.com/lyric-ttml-internal">'
                '<songwriters><songwriter>%s</songwriter></songwriters></iTunesMetadata></metadata></head>'
                '<body dur="%s">%s</body></tt>' % (s["artist"], ts(dur), "".join(divs)))

    # ---- resolution for queues ----
    def to_catalog_song(self, sid):
        sid = str(sid)
        if sid.startswith("i."):
            sid = sid[2:]
        return sid if sid in self.songs else None


class ApiError(Exception):
    pass


def _int(params, key, default, lo=0, hi=None):
    try:
        v = int(params.get(key, default))
    except (TypeError, ValueError):
        raise ApiError("400 Bad Request: parameter %s must be an integer" % key)
    v = max(lo, v)
    return min(hi, v) if hi is not None else v


def _page(items, params, href, default_limit=25, max_limit=100):
    limit = _int(params, "limit", default_limit, 1, max_limit)
    offset = _int(params, "offset", 0)
    chunk = items[offset:offset + limit]
    out = {"data": chunk, "meta": {"total": len(items)}}
    if offset + limit < len(items):
        out["next"] = "%s?offset=%d" % (href, offset + limit)
    return out


_CHART_NAMES = {"songs": "Top Songs", "albums": "Top Albums", "playlists": "Top Playlists"}


def _mock_charts(lib, params):
    """GET /v1/catalog/{sf}/charts: {"results": {type: [chart objects]}} like Apple's."""
    types = params.get("types")
    if isinstance(types, list):
        types = ",".join(types)
    types = [t.strip() for t in str(types or "").split(",") if t.strip()]
    if not types:
        raise ApiError("400 Bad Request: missing types")
    chart = str(params.get("chart") or "most-played")
    if chart != "most-played":
        raise ApiError("400 Bad Request: unknown chart %s" % chart)
    genre = str(params.get("genre") or "")
    names = lib.genre_names(genre)
    limit = _int(params, "limit", 20, 1, 200)
    offset = _int(params, "offset", 0)

    def ok(genres):
        return names is None or bool(names & set(genres))

    pools = {
        "songs": lambda: [lib.song_res(x) for x in sorted(
            (x for x in lib.songs if ok(lib.songs[x]["genres"])), key=lambda x: -lib.popularity[x])],
        "albums": lambda: [lib.album_res(a) for a in sorted(
            (a for a in lib.albums if ok(lib.albums[a]["genres"])),
            key=lambda a: -sum(lib.popularity[x] for x in lib.album_tracks[a]) / len(lib.album_tracks[a]))],
        "playlists": lambda: [lib.playlist_res(p) for p in sorted(
            (p for p, v in lib.catalog_playlists.items() if v["type"] == "editorial"
             and ok({g for x in v["tracks"] for g in lib.songs[x]["genres"]})),
            key=lambda p: (not lib.catalog_playlists[p].get("chart"), -lib.playlist_popularity[p]))],
    }
    results, order = {}, []
    for t in types:
        if t not in pools or t in results:
            continue
        items = pools[t]()
        q = "chart=%s%s&limit=%d&types=%s" % (chart, "&genre=" + genre if genre else "", limit, t)
        href = "/v1/catalog/%s/charts?%s" % (lib.sf, q)
        c = {"chart": chart, "name": _CHART_NAMES[t], "orderId": "%s:%s" % (chart, t),
             "href": href + ("&offset=%d" % offset if offset else ""), "data": items[offset:offset + limit]}
        if offset + limit < len(items):
            c["next"] = "%s&offset=%d" % (href, offset + limit)
        results[t] = [c]
        order.append(t)
    return {"results": results, "meta": {"results": {"order": order}}}


_VIEW_TITLES = {"top-songs": "Top Songs", "full-albums": "Albums", "singles": "Singles & EPs",
                "similar-artists": "Similar Artists", "latest-release": "Latest Release"}


def _csv(v):
    if isinstance(v, list):
        v = ",".join(str(x) for x in v)
    return [x.strip() for x in str(v or "").split(",") if x.strip()]


def _artist_view(lib, arid, name, params, limit_key="limit"):
    """One artist view, shaped like Apple's: {href, attributes:{title}, data, next?}."""
    href = "/v1/catalog/%s/artists/%s/view/%s" % (lib.sf, arid, name)
    albums = sorted(lib.artist_albums[arid], key=lambda a: lib.albums[a].get("date") or "%d-06-01" % lib.albums[a]["year"],
                    reverse=True)
    if name == "top-songs":
        songs = sorted((x for x, v in lib.songs.items() if v["artistId"] == arid), key=lambda x: -lib.popularity[x])
        items, lim = [lib.song_res(x) for x in songs], (10, 20)
    elif name == "full-albums":
        items, lim = [lib.album_res(a) for a in albums if not lib.albums[a]["single"]], (10, 25)
    elif name == "singles":
        items, lim = [lib.album_res(a) for a in albums if lib.albums[a]["single"]], (10, 25)
    elif name == "latest-release":
        items, lim = [lib.album_res(a) for a in albums[:1]], (1, 1)
    else:  # similar-artists
        g = set(lib.artists[arid]["genres"])
        others = sorted((a for a in lib.artists if a != arid), key=lambda a: (-len(g & set(lib.artists[a]["genres"])), a))
        items, lim = [lib.artist_res(a) for a in others], (10, 20)
    p = dict(params)
    if limit_key != "limit":
        p.pop("limit", None)
        if limit_key in params:
            p["limit"] = params[limit_key]
    out = _page(items, p, href, *lim)
    out["href"] = href
    out["attributes"] = {"title": _VIEW_TITLES[name]}
    return out


def _mock_stations(lib, params, authorized):
    """GET /v1/catalog/{sf}/stations: ids=…, filter[featured]=apple-music-live-radio, filter[identity]=personal."""
    if params.get("ids"):
        return {"data": [lib.station_res(r) for r in _csv(params["ids"]) if lib.station_info(r)]}
    featured = str(params.get("filter[featured]") or "")
    identity = str(params.get("filter[identity]") or "")
    if featured:
        if featured != "apple-music-live-radio":
            raise ApiError("400 Bad Request: unknown filter[featured] %s" % featured)
        return {"data": [lib.station_res(r) for r, m in lib.station_meta.items() if m.get("live")]}
    if identity:
        if identity != "personal":
            raise ApiError("400 Bad Request: unknown filter[identity] %s" % identity)
        if not authorized:
            raise ApiError("401 Unauthorized: user is not signed in (call authorize)")
        return {"data": [lib.station_res(r) for r, m in lib.station_meta.items() if m.get("personal")]}
    raise ApiError("400 Bad Request: missing ids or filter")


def _search_pools(lib, term):
    words = term.split()

    def hit(*fields):
        hay = " ".join(fields).lower()
        return all(w in hay for w in words)

    return {
        "artists": [lib.artist_res(a) for a, v in lib.artists.items() if hit(v["name"])],
        "songs": [lib.song_res(x) for x in sorted((x for x, v in lib.songs.items() if hit(v["name"], v["artist"], v["album"])),
                                                   key=lambda x: -lib.popularity[x])],
        "albums": [lib.album_res(a) for a, v in lib.albums.items() if hit(v["name"], v["artist"])],
        "playlists": [lib.playlist_res(p) for p, v in lib.catalog_playlists.items() if hit(v["name"])],
        "stations": [lib.station_res(r) for r, v in lib.stations.items() if hit(v)],
    }


def _top_results(pools, types, n):
    """Mixed best matches: the first hit of each type in turn (artists first), at most n."""
    out, i = [], 0
    while len(out) < n:
        added = False
        for t in ("artists", "songs", "albums", "playlists", "stations"):
            if t in types and i < len(pools[t]) and len(out) < n:
                out.append(pools[t][i])
                added = True
        if not added:
            break
        i += 1
    return out


def _mock_suggestions(lib, params):
    term = str(params.get("term", "")).strip().lower()
    if not term:
        raise ApiError("400 Bad Request: missing term")
    kinds = _csv(params.get("kinds") or "terms")
    if not set(kinds) <= {"terms", "topResults"}:
        raise ApiError("400 Bad Request: kinds must be terms and/or topResults")
    types = _csv(params.get("types") or "songs,albums,artists,playlists")
    limit = _int(params, "limit", 10, 1, 20)
    out = []
    if "terms" in kinds:
        names = [v["name"] for v in lib.artists.values()] + \
            [v["name"] for x, v in sorted(lib.songs.items(), key=lambda kv: -lib.popularity[kv[0]])] + \
            [v["name"] for v in lib.albums.values()] + [v["name"] for v in lib.catalog_playlists.values()]
        seen = []
        for nm in names:
            low = re.sub(r"\s+-\s+single$|\s*\(feat\..*\)$", "", nm.lower())
            if term in low and low not in seen:
                seen.append(low)
        seen.sort(key=lambda x: (not x.startswith(term), len(x)))
        for low in seen[:max(1, limit // 2)]:
            out.append({"kind": "terms", "searchTerm": low, "displayTerm": low})
    if "topResults" in kinds:
        pools = _search_pools(lib, term)
        for r in _top_results(pools, set(types), max(1, limit - len(out))):
            out.append({"kind": "topResults", "content": r})
    return {"results": {"suggestions": out}}


def _body_data(body, what):
    data = body.get("data") if isinstance(body, dict) else None
    if not isinstance(data, list) or not all(isinstance(x, dict) and x.get("id") for x in data):
        raise ApiError("400 Bad Request: %s must be {\"data\":[{\"id\",\"type\"}]}" % what)
    return data


_RATING_TYPES = ("songs", "albums", "playlists", "library-songs", "library-albums", "library-playlists")


def _rating_target(lib, rtype, rid):
    ok = {"songs": lambda: rid in lib.songs, "albums": lambda: rid in lib.albums,
          "playlists": lambda: rid in lib.catalog_playlists,
          "library-songs": lambda: rid.startswith("i.") and rid[2:] in lib.lib_song_ids,
          "library-albums": lambda: rid.startswith("l.") and rid[2:] in lib.lib_album_ids,
          "library-playlists": lambda: rid in lib.library_playlists}[rtype]()
    if not ok:
        raise ApiError("404 Not Found: %s %s" % (rtype, rid))


def _rating_res(rtype, rid, value):
    return {"data": [{"id": rid, "type": "ratings", "href": "/v1/me/ratings/%s/%s" % (rtype, rid),
                      "attributes": {"value": value}}]}


def _mock_write(lib, path, params, method, body):
    """POST/PUT/DELETE endpoints (library adds, playlist creation/editing, ratings)."""
    mm = re.fullmatch(r"/v1/me/ratings/([^/]+)/([^/]+)", path)
    if mm:
        rtype, rid = mm.group(1), mm.group(2)
        if rtype not in _RATING_TYPES:
            raise ApiError("400 Bad Request: unknown rating type %s" % rtype)
        if method == "DELETE":
            lib.ratings.pop((rtype, rid), None)
            return {}
        if method != "PUT":
            raise ApiError("405 Method Not Allowed: %s %s" % (method, path))
        _rating_target(lib, rtype, rid)
        attrs = body.get("attributes") if isinstance(body, dict) else None
        value = attrs.get("value") if isinstance(attrs, dict) else None
        if not isinstance(body, dict) or body.get("type") != "rating" or value not in (1, -1) or isinstance(value, bool):
            raise ApiError('400 Bad Request: body must be {"type":"rating","attributes":{"value":1|-1}}')
        lib.ratings[(rtype, rid)] = value
        return _rating_res(rtype, rid, value)
    if method != "POST":
        raise ApiError("405 Method Not Allowed: %s %s" % (method, path))
    if path == "/v1/me/library":
        songs, albums, pls = (_csv(params.get("ids[%s]" % k)) for k in ("songs", "albums", "playlists"))
        if not (songs or albums or pls):
            raise ApiError("400 Bad Request: missing ids[songs] / ids[albums] / ids[playlists]")
        for x in songs:
            if x not in lib.songs:
                raise ApiError("404 Not Found: song %s" % x)
        for x in albums:
            if x not in lib.albums:
                raise ApiError("404 Not Found: album %s" % x)
        for x in pls:
            if x not in lib.catalog_playlists:
                raise ApiError("404 Not Found: playlist %s" % x)
        new_songs = list(songs) + [t for a in albums for t in lib.album_tracks[a]]
        for x in new_songs:
            if x not in lib.lib_song_ids:
                lib.lib_song_ids.append(x)
        lib.lib_album_ids = sorted(set(lib.lib_album_ids) | {lib.songs[x]["albumId"] for x in new_songs})
        for a in albums + [lib.songs[x]["albumId"] for x in songs]:
            key = ("library-albums", "l." + a)
            if key in lib.added_order:
                lib.added_order.remove(key)
            lib.added_order.insert(0, key)
        for x in pls:
            if not any(v.get("catalogId") == x for v in lib.library_playlists.values()):
                c = lib.catalog_playlists[x]
                pid = "p.Mock%04d" % (len(lib.library_playlists) + 1)
                lib.library_playlists[pid] = {"id": pid, "name": c["name"], "tracks": list(c["tracks"]),
                                              "color": c["color"], "catalogId": x, "description": c["short"]}
                lib.added_order.insert(0, ("library-playlists", pid))
        return {}  # Apple: 202 Accepted, empty body
    if path == "/v1/me/library/playlists":
        attrs = body.get("attributes") if isinstance(body, dict) else None
        if not isinstance(attrs, dict) or not str(attrs.get("name") or "").strip():
            raise ApiError("400 Bad Request: attributes.name is required")
        tracks = []
        rel = body.get("relationships") or {}
        if rel:
            for t in _body_data(rel.get("tracks"), "relationships.tracks"):
                c = lib.to_catalog_song(t["id"])
                if c is None:
                    raise ApiError("404 Not Found: song %s" % t["id"])
                tracks.append(c)
        pid = "p.Mock%04d" % (len(lib.library_playlists) + 1)
        lib.library_playlists[pid] = {"id": pid, "name": str(attrs["name"]).strip(), "tracks": tracks,
                                      "color": _COLORS[len(lib.library_playlists) % len(_COLORS)],
                                      "description": str(attrs.get("description") or "")}
        lib.added_order.insert(0, ("library-playlists", pid))
        return {"data": [lib.lib_playlist_res(pid)]}  # Apple: 201 Created
    mm = re.fullmatch(r"/v1/me/library/playlists/([^/]+)/tracks", path)
    if mm:
        pid = mm.group(1)
        if pid not in lib.library_playlists:
            raise ApiError("404 Not Found: library playlist %s" % pid)
        if lib.library_playlists[pid].get("catalogId"):
            raise ApiError("403 Forbidden: playlist %s is not editable" % pid)
        add = []
        for t in _body_data(body, "body"):
            c = lib.to_catalog_song(t["id"])
            if c is None:
                raise ApiError("404 Not Found: song %s" % t["id"])
            add.append(c)
        lib.library_playlists[pid]["tracks"] += add
        return {}  # Apple: 204 No Content
    raise ApiError("404 Not Found: %s %s (not implemented in mock)" % (method, path))


def mock_api(lib, path, params, authorized, method="GET", body=None):
    params = params or {}
    if not isinstance(params, dict):
        raise ApiError("400 Bad Request: params must be an object")
    method = "GET" if method is None else str(method).upper()
    if method not in ("GET", "POST", "PUT", "DELETE"):
        raise ApiError("method must be GET, POST, PUT or DELETE")
    if body is not None and not isinstance(body, dict):
        raise ApiError("body must be a JSON object")
    if "?" in path:
        # `next` hrefs carry their query (offset=...); explicit params win
        from urllib.parse import parse_qsl

        path, qs = path.split("?", 1)
        params = dict(dict(parse_qsl(qs)), **params)
    path = path.rstrip("/")
    sf = lib.sf
    if (path.startswith("/v1/me/") or path == "/v1/me") and not authorized:
        raise ApiError("401 Unauthorized: user is not signed in (call authorize)")
    if method != "GET":
        if not path.startswith("/v1/me/"):
            raise ApiError("405 Method Not Allowed: %s %s" % (method, path))
        return _mock_write(lib, path, params, method, body)

    m = re.fullmatch(r"/v1/catalog/[^/]+/(.+)", path)
    if m:
        rest = m.group(1)
        if rest == "search/suggestions":
            return _mock_suggestions(lib, params)
        if rest == "search":
            term = str(params.get("term", "")).strip().lower()
            if not term:
                raise ApiError("400 Bad Request: missing term")
            types = _csv(params.get("types", "songs,albums,artists,playlists"))
            limit = _int(params, "limit", 5, 1, 25)
            results, order = {}, []
            pools = _search_pools(lib, term)
            if "topResults" in _csv(params.get("with")):
                top = _top_results(pools, set(types), 6)
                if top:
                    results["top"] = {"data": top}
                    order.append("top")
            for t in types:
                if t not in pools:
                    continue
                items = pools[t][:limit]
                if items:
                    entry = {"href": "/v1/catalog/%s/search?limit=%d&term=%s&types=%s" % (sf, limit, term, t),
                             "data": items}
                    if len(pools[t]) > limit:
                        entry["next"] = entry["href"] + "&offset=%d" % limit
                    results[t] = entry
                    order.append(t)
            return {"results": results, "meta": {"results": {"order": order, "rawOrder": order}}}
        if rest == "charts":
            return _mock_charts(lib, params)
        if rest == "genres":
            want = [x for x in str(params.get("ids", "")).split(",") if x]
            gids = [g for g in want if g in lib.genres] if want else list(lib.genres)
            return {"data": [lib.genre_res(g) for g in gids]}
        mm = re.fullmatch(r"genres/([^/]+)", rest)
        if mm:
            if mm.group(1) not in lib.genres:
                raise ApiError("404 Not Found: genre %s" % mm.group(1))
            return {"data": [lib.genre_res(mm.group(1))]}
        if rest == "playlists":
            want = [x for x in str(params.get("ids", "")).split(",") if x]
            if not want:
                raise ApiError("400 Bad Request: missing ids")
            return {"data": [lib.playlist_res(p) for p in want if p in lib.catalog_playlists]}
        mm = re.fullmatch(r"albums/([^/]+)", rest)
        if mm:
            if mm.group(1) not in lib.albums:
                raise ApiError("404 Not Found: album %s" % mm.group(1))
            return {"data": [lib.album_res(mm.group(1), tracks=True)]}
        mm = re.fullmatch(r"albums/([^/]+)/tracks", rest)
        if mm and mm.group(1) in lib.albums:
            return {"data": [lib.song_res(s) for s in lib.album_tracks[mm.group(1)]]}
        mm = re.fullmatch(r"songs/([^/]+)/lyrics", rest)
        if mm:
            sid = lib.to_catalog_song(mm.group(1))
            if not sid or not lib.songs[sid]["hasLyrics"]:
                raise ApiError("404 Not Found: no lyrics for %s" % mm.group(1))
            return {"data": [{"id": sid, "type": "lyrics", "attributes": {"ttml": lib.lyrics_ttml(sid),
                                                                       "playParams": {"id": sid, "kind": "lyric"}}}]}
        mm = re.fullmatch(r"songs/([^/]+)", rest)
        if mm:
            sid = lib.to_catalog_song(mm.group(1))
            if not sid:
                raise ApiError("404 Not Found: song %s" % mm.group(1))
            return {"data": [lib.song_res(sid)]}
        if rest == "songs":
            want = [x for x in str(params.get("ids", "")).split(",") if x]
            if not want:
                raise ApiError("400 Bad Request: missing ids")
            return {"data": [lib.song_res(s) for s in want if s in lib.songs]}
        if rest == "artists":
            want = _csv(params.get("ids"))
            if not want:
                raise ApiError("400 Bad Request: missing ids")
            return {"data": [lib.artist_res(a) for a in want if a in lib.artists]}
        mm = re.fullmatch(r"artists/([^/]+)(/view/([^/]+))?", rest)
        if mm:
            arid = mm.group(1)
            if arid not in lib.artists:
                raise ApiError("404 Not Found: artist %s" % arid)
            view = mm.group(3)
            if view is not None:
                if view not in _VIEW_TITLES:
                    raise ApiError("404 Not Found: artist view %s" % view)
                return _artist_view(lib, arid, view, params)
            r = lib.artist_res(arid)
            inc = _csv(params.get("include"))
            if "albums" in inc:
                r["relationships"]["albums"]["data"] = [lib.album_res(a) for a in lib.artist_albums[arid]]
            if "station" in inc:
                r["relationships"]["station"] = {"href": "/v1/catalog/%s/artists/%s/station" % (sf, arid),
                                                 "data": [lib.station_res("ra." + arid)]}
            if "genres" in inc:
                r["relationships"]["genres"] = {"data": [lib.genre_res(g) for g, v in lib.genres.items()
                                                         if v["name"] in lib.artists[arid]["genres"]]}
            views = _csv(params.get("views"))
            bad = [v for v in views if v not in _VIEW_TITLES]
            if bad:
                raise ApiError("400 Bad Request: unknown views %s" % ",".join(bad))
            if views:
                r["views"] = {v: _artist_view(lib, arid, v, params, "limit[views]") for v in views}
            return {"data": [r]}
        if rest == "stations":
            return _mock_stations(lib, params, authorized)
        mm = re.fullmatch(r"stations/([^/]+)", rest)
        if mm:
            if not lib.station_info(mm.group(1)):
                raise ApiError("404 Not Found: station %s" % mm.group(1))
            return {"data": [lib.station_res(mm.group(1))]}
        if rest == "station-genres":
            return {"data": [{"id": g, "type": "station-genres", "href": "/v1/catalog/%s/station-genres/%s" % (sf, g),
                              "attributes": {"name": v["name"]}} for g, v in lib.station_genres.items()]}
        mm = re.fullmatch(r"station-genres/([^/]+)/stations", rest)
        if mm:
            g = lib.station_genres.get(mm.group(1))
            if g is None:
                raise ApiError("404 Not Found: station genre %s" % mm.group(1))
            return _page([lib.station_res(r) for r in g["stations"]], params,
                         "/v1/catalog/%s/%s" % (sf, rest), 25, 100)
        mm = re.fullmatch(r"playlists/([^/]+)(/tracks)?", rest)
        if mm:
            pid = mm.group(1)
            if pid not in lib.catalog_playlists:
                raise ApiError("404 Not Found: playlist %s" % pid)
            if mm.group(2):
                return {"data": [lib.song_res(s) for s in lib.catalog_playlists[pid]["tracks"]]}
            return {"data": [lib.playlist_res(pid, tracks=True)]}
        raise ApiError("404 Not Found: %s (not implemented in mock)" % path)

    if path == "/v1/me/storefront":
        return {"data": [{"id": sf, "type": "storefronts", "href": "/v1/storefronts/" + sf,
                          "attributes": {"name": "United States", "defaultLanguageTag": "en-US",
                                         "supportedLanguageTags": ["en-US", "es-MX"],
                                         "explicitContentPolicy": "allowed"}}]}
    if path == "/v1/me/library/songs":
        return _page([lib.lib_song_res(s) for s in lib.lib_song_ids], params, path)
    if path == "/v1/me/library/albums":
        return _page([lib.lib_album_res(a) for a in lib.lib_album_ids], params, path)
    if path == "/v1/me/library/playlists":
        return _page([lib.lib_playlist_res(p) for p in lib.library_playlists], params, path)
    mm = re.fullmatch(r"/v1/me/library/albums/l\.([^/]+)(/tracks)?", path)
    if mm:
        alid = mm.group(1)
        if alid not in lib.lib_album_ids:
            raise ApiError("404 Not Found: library album l.%s" % alid)
        owned = set(lib.lib_song_ids)
        tracks = [lib.lib_song_res(s) for s in lib.album_tracks[alid] if s in owned]
        if mm.group(2):
            return _page(tracks, params, path, 100, 100)
        r = lib.lib_album_res(alid)
        if "tracks" in str(params.get("include", "")):
            r["relationships"] = {"tracks": {"href": path + "/tracks", "data": tracks}}
        return {"data": [r]}
    if path == "/v1/me/library/recently-added":
        # Like Apple: library albums/playlists mixed with catalog albums, at most 25 per page.
        # (items added through POST /v1/me/library or created playlists come first)
        added = [lib.container_res(k, i) for k, i in lib.added_order]
        seen = {(r["type"], r["id"]) for r in added}
        items = added + [r for r in [lib.lib_album_res(a) for a in lib.lib_album_ids[:6]] +
                         [lib.lib_playlist_res(p) for p in lib.library_playlists] +
                         [lib.album_res(a) for a in list(lib.albums)[-4:]] if (r["type"], r["id"]) not in seen]
        return _page(items, params, path, 10, 25)
    mm = re.fullmatch(r"/v1/me/library/playlists/([^/]+)(/tracks)?", path)
    if mm:
        pid = mm.group(1)
        if pid not in lib.library_playlists:
            raise ApiError("404 Not Found: library playlist %s" % pid)
        if not mm.group(2):
            return {"data": [lib.lib_playlist_res(pid)]}
        return _page([lib.lib_song_res(s) for s in lib.library_playlists[pid]["tracks"]], params, path, 100, 300)
    if path == "/v1/me/recent/played/tracks":
        return _page([lib.song_res(s) for s in lib.recent], params, path, 10, 30)
    if path == "/v1/me/recent/played":
        # recently played containers (albums / playlists / stations), newest first
        return _page([lib.container_res(k, i) for k, i in lib.recent_containers], params, path, 10, 30)
    if path == "/v1/me/recent/radio-stations":
        return _page([lib.container_res(k, i) for k, i in lib.recent_containers if k == "stations"],
                     params, path, 10, 30)
    mm = re.fullmatch(r"/v1/me/ratings/([^/]+)/([^/]+)", path)
    if mm:
        rtype, rid = mm.group(1), mm.group(2)
        if rtype not in _RATING_TYPES:
            raise ApiError("400 Bad Request: unknown rating type %s" % rtype)
        if (rtype, rid) not in lib.ratings:
            raise ApiError("404 Not Found: no rating for %s %s" % (rtype, rid))
        return _rating_res(rtype, rid, lib.ratings[(rtype, rid)])
    mm = re.fullmatch(r"/v1/me/ratings/([^/]+)", path)
    if mm:
        rtype = mm.group(1)
        if rtype not in _RATING_TYPES:
            raise ApiError("400 Bad Request: unknown rating type %s" % rtype)
        want = _csv(params.get("ids"))
        if not want:
            raise ApiError("400 Bad Request: missing ids")
        return {"data": [_rating_res(rtype, i, lib.ratings[(rtype, i)])["data"][0]
                         for i in want if (rtype, i) in lib.ratings]}
    if path == "/v1/me/history/heavy-rotation":
        items = [lib.album_res(a) for a in list(lib.albums)[:6]] + \
                [lib.playlist_res(p) for p in list(lib.catalog_playlists)[:2]]
        return _page(items, params, path, 10, 25)
    if path == "/v1/me/recommendations":
        newest = sorted(lib.albums, key=lambda a: lib.albums[a].get("date") or "%d-06-01" % lib.albums[a]["year"],
                        reverse=True)
        fav = lib.artists[lib.songs[lib.lib_song_ids[0]]["artistId"]]
        fav_g = set(fav["genres"])
        like_fav = [a for a in lib.albums if fav_g & set(lib.albums[a]["genres"])
                    and lib.albums[a]["artistId"] != fav["id"] and not lib.albums[a]["single"]]
        groups = [
            ("6-mockMadeForYou", "Made for You", ["playlists"],
             [lib.playlist_res(p) for p in lib.personal_mixes]),
            ("6-mockRecentlyPlayed", "Recently Played", ["albums", "playlists", "stations"],
             [lib.container_res(k, i) for k, i in lib.recent_containers[:8]]),
            ("6-mockNewReleases", "New Releases for You", ["albums"],
             [lib.album_res(a) for a in newest[:8]]),
            ("6-mockBecauseYouListened", "Because You Listened to %s" % fav["name"], ["albums"],
             [lib.album_res(a) for a in like_fav[:8]]),
            ("6-mockStations", "Stations for You", ["stations"],
             [lib.station_res(r) for r in ["ra.u-mock-personal", "ra." + fav["id"], "ra.mock-1", "ra.mock-2",
                                           "ra.mock-g1-1", "ra.mock-g3-2"]]),
            ("6-mockTopPicks", "Top Picks for You", ["playlists", "albums"],
             [lib.playlist_res(p) for p in lib.personal_mixes[:2]] +
             [lib.playlist_res(p) for p in sorted((p for p, v in lib.catalog_playlists.items() if v["type"] == "editorial"),
                                                  key=lambda p: -lib.playlist_popularity[p])[:3]] +
             [lib.album_res(a) for a in newest[:2]]),
        ]
        data = [{"id": gid, "type": "personal-recommendation", "href": "/v1/me/recommendations/" + gid,
                 "attributes": {"title": {"stringForDisplay": title}, "kind": "music-recommendations",
                                "isGroupRecommendation": False, "resourceTypes": rtypes,
                                "nextUpdateDate": "2026-12-11T08:00:00Z"},
                 "relationships": {"contents": {"href": "/v1/me/recommendations/%s/contents" % gid,
                                                "data": contents}}}
                for gid, title, rtypes, contents in groups]
        return _page(data, params, path, 10, 30)
    raise ApiError("404 Not Found: %s (not implemented in mock)" % path)


class MockPlayer:
    def __init__(self, lib, speed=1.0, authorized=True, rng_seed=None):
        self.lib = lib
        self.speed = speed
        self.authorized = authorized
        self.rnd = random.Random(rng_seed)
        self.queue = []      # catalog song ids
        self.orig = []
        self.pos = -1
        self.t = 0.0
        self.state = "none"
        self.volume = 1.0
        self.repeat = 0
        self.shuffle = False
        self.autoplay = False
        self.quality = "high"
        self.last_time_emit = 0.0
        # crossfade (same rules as the page JS): gain multiplies self.volume, never reported
        self.crossfade = CROSSFADE_DEFAULT
        self.stop_after_current = False  # only the real engine mixes; kept for parity
        self.fade_gain = 1.0
        self.out_span = None   # fade-out running: seconds remaining when it started
        self.fade_in = False   # fade-in running (only after a natural advance)

    # ---- helpers ----
    def dur(self):
        if 0 <= self.pos < len(self.queue):
            return self.lib.songs[self.queue[self.pos]]["durationMs"] / 1000.0
        return 0.0

    def item(self, sid):
        r = self.lib.song_res(sid)
        a = r["attributes"]
        return {"id": sid, "type": "songs", "name": a["name"], "artist": a["artistName"],
                "album": a["albumName"], "artworkUrl": a["artwork"]["url"],
                "durationMs": a["durationInMillis"], "isrc": a["isrc"], "genres": a["genreNames"],
                "artistId": self.lib.songs[sid]["artistId"], "albumId": self.lib.songs[sid]["albumId"],
                "url": a["url"], "trackNumber": a["trackNumber"], "discNumber": a["discNumber"],
                "composer": a["composerName"], "releaseDate": a["releaseDate"]}

    def set_state(self, s):
        if s != self.state:
            self.state = s
            event("state", state=s)

    def emit_time(self):
        self.last_time_emit = time.monotonic()
        event("time", position=round(self.t, 3), duration=self.dur())

    def emit_queue(self):
        event("queue", position=self.pos, length=len(self.queue))

    # ---- crossfade ----
    def effective_volume(self):
        """What the audio output would get: the user's volume times the fade gain."""
        return self.volume * self.fade_gain

    def reset_fade(self):
        self.out_span = None
        self.fade_in = False
        self.fade_gain = 1.0

    def update_fade(self):
        curve = lambda x: math.sin(min(1.0, max(0.0, x)) * math.pi / 2)  # equal-power
        d, t = self.dur(), self.t
        rem = d - t
        gin = 1.0
        if self.fade_in:
            span = min(self.crossfade, FADE_IN_MAX)
            x = t / span if span > 0 else 1.0
            if x >= 1:
                self.fade_in = False
            else:
                gin = curve(x)
        if self.out_span is not None and (self.crossfade <= 0 or self.repeat == 1 or rem > self.out_span + 0.5):
            self.out_span = None
        win = min(self.crossfade, d / 3)
        if (self.out_span is None and self.state == "playing" and self.crossfade > 0 and self.repeat != 1
                and d > 0 and t > 0 and rem <= win):
            self.out_span = max(0.05, rem)
        gout = curve(max(0.0, rem) / self.out_span) if self.out_span is not None else 1.0
        self.fade_gain = gin * gout

    def go(self, idx, play=True, t=0.0):
        """Make queue[idx] current at time t; play=False leaves the state to the caller."""
        self.reset_fade()
        self.pos = idx
        self.t = max(0.0, min(float(t), self.dur()))
        event("item", item=self.item(self.queue[idx]))
        self.emit_queue()
        if play:
            self.set_state("loading")
            self.set_state("playing")
        self.emit_time()

    def resolve(self, sid):
        c = self.lib.to_catalog_song(sid)
        if c is None:
            raise ApiError("song not found: %s" % sid)
        return c

    def station_songs(self, n, exclude=()):
        pool = [s for s in self.lib.songs if s not in exclude] or list(self.lib.songs)
        return self.rnd.sample(pool, min(n, len(pool)))

    def similar_songs(self, genres, n, exclude=()):
        """n random songs, those sharing a genre with `genres` first."""
        g = set(genres or ())
        match = [s for s in self.lib.songs if s not in exclude and (not g or g & set(self.lib.songs[s]["genres"]))]
        other = [s for s in self.lib.songs if s not in exclude and s not in match]
        self.rnd.shuffle(match)
        self.rnd.shuffle(other)
        return (match + other)[:n]

    def station_queue(self, rid):
        """Songs for a station id: curated/live/genre/personal stations, `ra.<artistId>`, `ra.<songId>`."""
        m = self.lib.station_info(rid)
        if m is None:
            raise ApiError("station not found: %s" % rid)
        if m.get("songId"):
            seed = m["songId"]
            return [seed] + self.similar_songs(m["genres"], 9, {seed})
        if m.get("artistId"):
            own = [s for s, v in self.lib.songs.items() if v["artistId"] == m["artistId"]]
            picks = self.rnd.sample(own, min(4, len(own)))
            rest = self.similar_songs(m["genres"], 10 - len(picks), set(own))
            q = picks[1:] + rest
            self.rnd.shuffle(q)
            return picks[:1] + q
        if m.get("personal"):
            pool = self.lib.lib_song_ids
            return self.rnd.sample(pool, min(10, len(pool)))
        if m.get("genres"):
            return self.similar_songs(m["genres"], 10)
        return self.station_songs(10)

    def finish(self):
        self.reset_fade()
        self.t = self.dur()
        self.emit_time()
        self.set_state("ended")
        self.set_state("completed")
        event("item", item=None)

    def advance(self, auto):
        natural = auto and self.out_span is not None
        if auto and self.repeat == 1:
            self.reset_fade()
            self.t = 0.0
            self.emit_time()
            return
        self._advance(auto)
        if natural and self.state == "playing":  # moved on to an item (not completed)
            self.fade_in = True
            self.update_fade()

    def _advance(self, auto):
        if self.pos + 1 < len(self.queue):
            self.go(self.pos + 1)
        elif self.repeat == 2 and self.queue:
            self.go(0)
        elif self.autoplay and self.queue:
            extra = self.station_songs(5, set(self.queue))
            self.queue += extra
            self.orig += extra
            self.go(self.pos + 1)
        elif auto:
            self.finish()

    def tick(self, dt):
        if self.state != "playing":
            return
        self.t += dt * self.speed
        if self.t >= self.dur():
            self.advance(True)
            return
        self.update_fade()
        if time.monotonic() - self.last_time_emit >= 0.24:
            self.emit_time()

    # ---- commands ----
    def handle(self, req):
        cmd = req["cmd"]
        fn = getattr(self, "cmd_" + cmd, None) if cmd else None
        if fn is None:
            raise ApiError("unknown cmd: %s" % cmd)
        return fn(req)

    def cmd_api(self, req):
        path = req.get("path")
        if not isinstance(path, str) or not path.startswith("/"):
            raise ApiError("path must start with /")
        return mock_api(self.lib, path, req.get("params"), self.authorized, req.get("method"), req.get("body"))

    def cmd_authorize(self, req):
        if not self.authorized:
            self.authorized = True
            event("auth", authorized=True)
        return {"authorized": True}

    def cmd_unauthorize(self, req):
        if self.authorized:
            self.authorized = False
            event("auth", authorized=False)
        return {}

    def _ids(self, req):
        v = req.get("ids")
        if not isinstance(v, list) or not v:
            raise ApiError("ids must be a non-empty array")
        return [str(x) for x in v]

    def cmd_setQueue(self, req):
        ids = self._ids(req)
        kind = req.get("kind")
        lib = self.lib
        if kind == "song":
            q = [self.resolve(ids[0])]
        elif kind == "songs":
            q = [self.resolve(i) for i in ids]
        elif kind == "album":
            aid = ids[0][2:] if ids[0].startswith("l.") else ids[0]
            if aid not in lib.albums:
                raise ApiError("album not found: %s" % ids[0])
            q = list(lib.album_tracks[aid])
        elif kind == "playlist":
            pid = ids[0]
            if pid in lib.library_playlists:
                q = list(lib.library_playlists[pid]["tracks"])
            elif pid in lib.catalog_playlists:
                q = list(lib.catalog_playlists[pid]["tracks"])
            else:
                raise ApiError("playlist not found: %s" % pid)
        elif kind == "station":
            q = self.station_queue(ids[0])
        else:
            raise ApiError("unknown queue kind: %s" % kind)
        start_time = req.get("startTime")
        if start_time is None:
            start_time = 0.0
        elif not isinstance(start_time, (int, float)) or isinstance(start_time, bool) or not start_time >= 0:
            raise ApiError("startTime must be a number >= 0")
        paused = req.get("paused") is True
        if isinstance(req.get("shuffle"), bool):
            self.shuffle = req["shuffle"]
        start = req.get("startIndex")
        start = start if isinstance(start, int) and not isinstance(start, bool) else 0
        start = max(0, min(start, len(q) - 1))
        self.orig = list(q)
        if self.shuffle:
            first = q.pop(start)
            self.rnd.shuffle(q)
            q.insert(0, first)
            start = 0
        self.queue = q
        if kind == "album":
            lib.played("library-albums" if ids[0].startswith("l.") else "albums", ids[0])
        elif kind == "playlist":
            lib.played("library-playlists" if ids[0] in lib.library_playlists else "playlists", ids[0])
        elif kind == "station":
            lib.played("stations", ids[0])
        self.start_at(start, float(start_time), paused)
        return {}

    def start_at(self, idx, start_time=0.0, paused=False):
        """go(idx), then seek to start_time; paused: prepare only (state "paused")."""
        if not paused:
            self.go(idx, t=start_time)
            return
        self.go(idx, play=False, t=start_time)
        self.set_state("paused")

    def cmd_play(self, req):
        if not self.queue:
            return {}
        if self.state == "completed":
            self.go(0)
        elif self.pos >= 0:
            self.set_state("playing")
            self.emit_time()
        return {}

    def cmd_pause(self, req):
        self.reset_fade()
        if self.state in ("playing", "loading", "waiting", "seeking"):
            self.set_state("paused")
            self.emit_time()
        return {}

    def cmd_toggle(self, req):
        return self.cmd_pause(req) if self.state == "playing" else self.cmd_play(req)

    def cmd_next(self, req):
        if self.queue:
            self.advance(False)
        return {}

    def cmd_previous(self, req):
        if self.pos > 0:
            self.go(self.pos - 1, play=True)
        elif self.pos == 0:
            self.t = 0.0
            self.emit_time()
        return {}

    def cmd_stop(self, req):
        self.reset_fade()
        if self.pos >= 0:
            self.t = 0.0
            self.set_state("stopped")
            self.emit_time()
        return {}

    def cmd_seek(self, req):
        try:
            p = float(req.get("position"))
        except (TypeError, ValueError):
            raise ApiError("position must be a number")
        if self.pos < 0:
            return {}
        prev = self.state
        self.reset_fade()
        self.set_state("seeking")
        self.t = max(0.0, min(p, self.dur()))
        self.set_state(prev if prev != "seeking" else "playing")
        self.update_fade()
        self.emit_time()
        return {}

    def cmd_volume(self, req):
        try:
            v = float(req.get("value"))
        except (TypeError, ValueError):
            raise ApiError("value must be a number")
        self.volume = max(0.0, min(1.0, v))
        event("volume", value=self.volume)
        return {}

    def _insert(self, ids, at_next):
        songs = [self.resolve(i) for i in ids]
        if not self.queue:
            self.queue = list(songs)
            self.orig = list(songs)
            self.go(0)
            return
        if at_next:
            self.queue[self.pos + 1:self.pos + 1] = songs
            cur = self.queue[self.pos]
            at = self.orig.index(cur) + 1 if cur in self.orig else len(self.orig)
            self.orig[at:at] = songs
        else:
            self.queue += songs
            self.orig += songs
        self.emit_queue()

    def cmd_playNext(self, req):
        self._insert(self._ids(req), True)
        return {}

    def cmd_playLater(self, req):
        self._insert(self._ids(req), False)
        return {}

    def cmd_changeToIndex(self, req):
        i = req.get("index")
        if not isinstance(i, int) or isinstance(i, bool) or not 0 <= i < len(self.queue):
            raise ApiError("index out of range: %r" % (i,))
        self.go(i)
        return {}

    def cmd_setAutoplay(self, req):
        self.autoplay = bool(req.get("on"))
        return {}

    def cmd_setQuality(self, req):
        q = req.get("quality")
        if q not in QUALITY_BITRATE:
            raise ApiError('quality must be "high" or "standard"')
        self.quality = q
        return {"quality": q}

    def cmd_setStopAfterCurrent(self, req):
        self.stop_after_current = bool(req.get("on"))
        return {}

    def cmd_setCrossfade(self, req):
        v = clamp_crossfade(req.get("seconds"))
        if v is None:
            raise ApiError("seconds must be a number")
        self.crossfade = v
        self.update_fade()
        return {"seconds": v}

    def cmd_setRepeat(self, req):
        m = req.get("mode")
        if m not in (0, 1, 2) or isinstance(m, bool):
            raise ApiError("mode must be 0, 1 or 2")
        self.repeat = m
        return {}

    def cmd_setShuffle(self, req):
        on = bool(req.get("on"))
        if on == self.shuffle:
            return {}
        self.shuffle = on
        if self.pos < 0:
            return {}
        cur = self.queue[self.pos]
        if on:
            rest = self.queue[self.pos + 1:]
            self.rnd.shuffle(rest)
            self.queue = self.queue[:self.pos + 1] + rest
        else:
            self.queue = list(self.orig)
            self.pos = self.queue.index(cur)
        self.emit_queue()
        return {}

    # ---- queue editing (upcoming items only; the current item is fixed) ----
    def _qindex(self, req, key):
        i = req.get(key)
        if not isinstance(i, int) or isinstance(i, bool):
            raise ApiError("%s must be an integer" % key)
        if not 0 <= i < len(self.queue):
            raise ApiError("%s out of range: %d" % (key, i))
        return i

    def _sync_orig(self, removed=()):
        if not self.shuffle:
            self.orig = list(self.queue)
            return
        for sid in removed:
            if sid in self.orig:
                self.orig.remove(sid)

    def cmd_removeFromQueue(self, req):
        i = self._qindex(req, "index")
        if i == self.pos:
            raise ApiError("cannot remove the current item")
        sid = self.queue.pop(i)
        if i < self.pos:
            self.pos -= 1
        self._sync_orig([sid])
        self.emit_queue()
        return {}

    def cmd_moveInQueue(self, req):
        a, b = self._qindex(req, "from"), self._qindex(req, "to")
        if self.pos in (a, b):
            raise ApiError("cannot move the current item")
        if a < self.pos or b < self.pos:
            raise ApiError("only upcoming items can be moved")
        self.queue.insert(b, self.queue.pop(a))
        self._sync_orig()
        self.emit_queue()
        return {}

    def cmd_clearQueue(self, req):
        removed = self.queue[self.pos + 1:]
        del self.queue[self.pos + 1:]
        self._sync_orig(removed)
        self.emit_queue()
        return {}

    def cmd_startStation(self, req):
        kind = req.get("kind")
        v = req.get("ids")
        if isinstance(v, list) and v:
            sid = str(v[0])
        elif isinstance(req.get("itemId"), str) and req["itemId"]:
            sid = req["itemId"]
        else:
            raise ApiError("ids must be a non-empty array")
        lib = self.lib
        if kind == "song":
            seed = self.resolve(sid)
            rid = "ra." + seed
        elif kind == "artist":
            if sid not in lib.artists:
                raise ApiError("artist not found: %s" % sid)
            rid = "ra." + sid
        elif kind in ("album", "playlist"):
            if kind == "album":
                aid = sid[2:] if sid.startswith("l.") else sid
                if aid not in lib.albums:
                    raise ApiError("album not found: %s" % sid)
                tracks = lib.album_tracks[aid]
            else:
                pl = lib.library_playlists.get(sid) or lib.catalog_playlists.get(sid)
                if pl is None:
                    raise ApiError("playlist not found: %s" % sid)
                tracks = pl["tracks"]
            if not tracks:
                raise ApiError("no songs to seed a station from")
            genres = sorted({g for t in tracks for g in lib.songs[t]["genres"]})
            q = self.similar_songs(genres, 10)
            rid = None
        else:
            raise ApiError("kind must be song, artist, album or playlist")
        if rid is not None:
            q = self.station_queue(rid)
            lib.played("stations", rid)
        self.orig = list(q)
        self.queue = q
        self.go(0)
        return {}

    def cmd_getQueue(self, req):
        return {"position": self.pos, "items": [self.item(s) for s in self.queue]}


def run_mock_needs_token():
    """Mock of run_needs_token: fetchToken succeeds without any network access."""
    event("ready", authorized=False, storefront="", version="mock-" + ENGINE_VERSION,
          needsToken=True, webTokenAllowed=True)
    q = queue.Queue()
    start_stdin_thread(q.put, lambda: q.put(None))
    while True:
        line = q.get()
        if line is None:
            return 0
        req, err = parse_request(line)
        if err:
            event("error", message=err, fatal=False)
            continue
        if req["cmd"] == "quit":
            respond_ok(req["id"])
            return 0
        if req["cmd"] == "fetchToken":
            time.sleep(0.3)
            respond_ok(req["id"], {"restart": True})
        else:
            respond_err(req["id"], "signed out (no developer token)")


def run_mock(speed, authorized, quality="high", crossfade=CROSSFADE_DEFAULT):
    lib = MockLibrary("us")
    player = MockPlayer(lib, speed=speed, authorized=authorized)
    player.quality = quality
    player.crossfade = crossfade
    q = queue.Queue()
    start_stdin_thread(q.put, lambda: q.put(None))
    stop = threading.Event()

    def on_signal(*_):
        stop.set()
        q.put(None)

    signal.signal(signal.SIGTERM, on_signal)
    signal.signal(signal.SIGINT, on_signal)
    event("ready", authorized=authorized, storefront=lib.sf, version="mock-" + ENGINE_VERSION,
          quality=player.quality, crossfade=player.crossfade)
    event("volume", value=player.volume)
    last = time.monotonic()
    while not stop.is_set():
        try:
            line = q.get(timeout=0.05)
        except queue.Empty:
            line = ""
        now = time.monotonic()
        player.tick(now - last)
        last = now
        if line is None:
            return 0
        if not line:
            continue
        req, err = parse_request(line)
        if err:
            event("error", message=err, fatal=False)
            continue
        if req["cmd"] == "quit":
            respond_ok(req["id"])
            return 0
        try:
            respond_ok(req["id"], player.handle(req))
        except ApiError as e:
            respond_err(req["id"], e)
        except Exception as e:  # never die on a bad request
            elog("mock error:", repr(e))
            respond_err(req["id"], "internal error: %r" % e)
    return 0


# --------------------------------------------------------------------------


def main(argv=None):
    ap = argparse.ArgumentParser(description="amlite playback engine")
    ap.add_argument("--mock", action="store_true", help="fake engine with fake data (no Qt/token)")
    ap.add_argument("--speed", type=float, default=1.0, help="mock: playback time multiplier")
    ap.add_argument("--unauthorized", action="store_true", help="mock: start signed out")
    ap.add_argument("--no-token", action="store_true",
                    help="mock: start with no developer token (tests the sign-in flow)")
    ap.add_argument("--config", help="config.toml path (default ~/.config/amlite/config.toml)")
    ap.add_argument("--probe-media", action="store_true",
                    help="check Widevine + MSE AAC with the engine's settings, print JSON, exit")
    args = ap.parse_args(argv)
    _setup_stdio()
    if args.mock:
        if args.no_token:
            return run_mock_needs_token()
        mcfg, _ = load_config(args.config)
        return run_mock(max(0.01, args.speed), not args.unauthorized, playback_quality(mcfg),
                        playback_crossfade(mcfg))
    cfg, err = load_config(args.config)
    if err:
        return run_failed(err)
    if args.probe_media:
        return run_real(cfg, "", probe=True)
    token, source, err = resolve_token(cfg)
    if not token:
        return run_needs_token(cfg, err)
    return run_real(cfg, token, source=source)


if __name__ == "__main__":
    rc = main()
    try:
        if _proto:
            _proto.flush()
        sys.stderr.flush()
    finally:
        os._exit(rc or 0)
