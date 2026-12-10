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
import os
import queue
import random
import re
import signal
import sys
import threading
import time

ENGINE_VERSION = "0.1.0"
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
  if (e.status && !parts.join(' ').includes(String(e.status))) parts.push('HTTP ' + e.status);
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
  };
  const cat = a.playParams && a.playParams.catalogId;
  if (cat && cat !== it.id) o.catalogId = String(cat);
  for (const k of Object.keys(o)) if (o[k] === undefined || o[k] === null) delete o[k];
  return o;
}

function num(x) { x = Number(x); return Number.isFinite(x) ? x : 0; }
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

function wire() {
  const on = (n, f) => music.addEventListener(n, (e) => { try { f(e); } catch (err) { log(n + ' handler: ' + errMsg(err)); } });
  on('playbackStateDidChange', (e) => {
    const s = (e && e.state !== undefined) ? e.state : music.playbackState;
    ev('state', {state: stateName(s)});
    sendTime(true);
  });
  on('playbackTimeDidChange', () => sendTime(false));
  on('playbackDurationDidChange', () => sendTime(true));
  on('nowPlayingItemDidChange', () => { ev('item', {item: mapItem(music.nowPlayingItem)}); ev('queue', queueInfo()); });
  on('queuePositionDidChange', () => ev('queue', queueInfo()));
  on('queueItemsDidChange', () => ev('queue', queueInfo()));
  on('playbackVolumeDidChange', () => ev('volume', {value: num(music.volume)}));
  on('authorizationStatusDidChange', () => { ev('auth', {authorized: !!music.isAuthorized}); setTimeout(persistSession, 0); });
  on('mediaPlaybackError', (e) => ev('error', {message: 'playback error: ' + errMsg(e && (e.error || e)), fatal: false}));
  on('storefrontIdentifierDidChange', () => log('storefront: ' + music.storefrontId));
}

// ---- commands -------------------------------------------------------------
function ids(req) {
  const v = req.ids;
  if (!Array.isArray(v) || !v.length) throw new Error('ids must be a non-empty array');
  return v.map(String);
}

async function dispatch(req) {
  switch (req.cmd) {
    case 'api': {
      if (typeof req.path !== 'string' || !req.path.startsWith('/')) throw new Error('path must start with /');
      let path = req.path;
      if (CFG.storefront) path = path.split('{{storefrontId}}').join(CFG.storefront);
      const r = await music.api.music(path, req.params || {});
      return r && r.data !== undefined ? r.data : r;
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
      const opts = {};
      switch (req.kind) {
        case 'song': opts.song = list[0]; break;
        case 'songs': opts.songs = list; break;
        case 'album': opts.album = list[0]; break;
        case 'playlist': opts.playlist = list[0]; break;
        case 'station': opts.station = list[0]; break;
        default: throw new Error('unknown queue kind: ' + req.kind);
      }
      if (typeof req.shuffle === 'boolean') music.shuffleMode = req.shuffle ? 1 : 0;
      if (Number.isInteger(req.startIndex)) opts.startWith = req.startIndex;
      opts.startPlaying = true;
      await music.setQueue(opts);
      if (!music.isPlaying) await music.play();
      return {};
    }
    case 'play': await music.play(); return {};
    case 'pause': await music.pause(); return {};
    case 'toggle': if (music.isPlaying) await music.pause(); else await music.play(); return {};
    case 'next': await music.skipToNextItem(); return {};
    case 'previous': await music.skipToPreviousItem(); return {};
    case 'stop': await music.stop(); return {};
    case 'seek': await music.seekToTime(num(req.position)); return {};
    case 'volume': music.volume = Math.min(1, Math.max(0, num(req.value))); return {};
    case 'playNext': await music.playNext({songs: ids(req)}); return {};
    case 'playLater': await music.playLater({songs: ids(req)}); return {};
    case 'changeToIndex':
      if (!Number.isInteger(req.index)) throw new Error('index must be an integer');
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
      music.repeatMode = m; return {};
    }
    case 'setShuffle': music.shuffleMode = req.on ? 1 : 0; return {};
    case 'getQueue': {
      const q = music.queue;
      return {position: queueInfo().position, items: q && q.items ? q.items.map(mapItem) : []};
    }
    default: throw new Error('unknown cmd: ' + req.cmd);
  }
}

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
  ev('ready', {authorized: !!music.isAuthorized, storefront: String(music.storefrontId || CFG.storefront || ''),
               version: String(MusicKit.version || ''), quality: qualityName(music.bitrate)});
  ev('volume', {value: num(music.volume)});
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


def build_page_html(token, storefront, qwebchannel_js, restore=None, quality="high"):
    cfg = {
        "restore": restore or {},
        "bitrate": QUALITY_BITRATE.get(quality, QUALITY_BITRATE["high"]),
        "token": token,
        "storefront": storefront,
        "build": ENGINE_VERSION,
        "musickitUrl": MUSICKIT_URL,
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
        S.quitting = True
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
                                    playback_quality(cfg)), QUrl(origin))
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
        for i, name in enumerate(["Today's Mock Hits", "Indie Essentials", "Chill Electronic",
                                  "Made For You: Discovery Mix"]):
            pid = "pl.mock%010d" % (i + 1)
            self.catalog_playlists[pid] = {"id": pid, "name": name, "curator": "Apple Music",
                                           "tracks": rnd.sample(all_ids, 20),
                                           "color": _COLORS[(i + 9) % len(_COLORS)]}
        self.stations = {"ra.mock-1": "Mock Radio", "ra.mock-2": "Synth Station"}
        self.recent = rnd.sample(all_ids, 15)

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
                "discNumber": 1, "releaseDate": "%d-06-01" % s["year"],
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
                "genreNames": a["genres"] + ["Music"], "releaseDate": "%d-06-01" % a["year"],
                "trackCount": len(self.album_tracks[alid]), "isSingle": False, "isComplete": True,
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
        return {"id": arid, "type": "artists", "href": "/v1/catalog/%s/artists/%s" % (self.sf, arid),
                "attributes": {"name": a["name"], "genreNames": a["genres"],
                               "artwork": self.art("27272a", a["name"], 2400),
                               "url": "https://music.apple.com/%s/artist/%s" % (self.sf, arid)},
                "relationships": {"albums": {"href": "/v1/catalog/%s/artists/%s/albums" % (self.sf, arid),
                                             "data": [{"id": x, "type": "albums"} for x in self.artist_albums[arid]]}}}

    def playlist_res(self, pid, tracks=False):
        p = self.catalog_playlists[pid]
        r = {"id": pid, "type": "playlists", "href": "/v1/catalog/%s/playlists/%s" % (self.sf, pid),
             "attributes": {"name": p["name"], "curatorName": p["curator"], "playlistType": "editorial",
                            "artwork": self.art(p["color"], p["name"], 1080),
                            "description": {"standard": "A mock playlist.", "short": "Mock."},
                            "lastModifiedDate": "2026-12-01T08:00:00Z",
                            "url": "https://music.apple.com/%s/playlist/%s" % (self.sf, pid),
                            "playParams": {"id": pid, "kind": "playlist"}}}
        if tracks:
            r["relationships"] = {"tracks": {"href": "/v1/catalog/%s/playlists/%s/tracks" % (self.sf, pid),
                                             "data": [self.song_res(s) for s in p["tracks"]]}}
        return r

    def lib_playlist_res(self, pid):
        p = self.library_playlists[pid]
        return {"id": pid, "type": "library-playlists", "href": "/v1/me/library/playlists/%s" % pid,
                "attributes": {"name": p["name"], "canEdit": True, "isPublic": False, "hasCatalog": False,
                               "description": {"standard": "My mock playlist"},
                               "artwork": self.art(p["color"], p["name"], 1080),
                               "dateAdded": "2025-01-02T10:00:00Z", "lastModifiedDate": "2026-11-30T10:00:00Z",
                               "playParams": {"id": pid, "kind": "playlist", "isLibrary": True}}}

    def station_res(self, rid):
        return {"id": rid, "type": "stations", "href": "/v1/catalog/%s/stations/%s" % (self.sf, rid),
                "attributes": {"name": self.stations[rid], "isLive": False,
                               "artwork": self.art("0f172a", self.stations[rid], 1080),
                               "playParams": {"id": rid, "kind": "radioStation", "format": "stream"},
                               "url": "https://music.apple.com/%s/station/%s" % (self.sf, rid)}}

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


def mock_api(lib, path, params, authorized):
    params = params or {}
    if not isinstance(params, dict):
        raise ApiError("400 Bad Request: params must be an object")
    path = path.split("?", 1)[0].rstrip("/")
    sf = lib.sf
    if path.startswith("/v1/me/") and not authorized:
        raise ApiError("401 Unauthorized: user is not signed in (call authorize)")

    m = re.fullmatch(r"/v1/catalog/[^/]+/(.+)", path)
    if m:
        rest = m.group(1)
        if rest == "search":
            term = str(params.get("term", "")).strip().lower()
            if not term:
                raise ApiError("400 Bad Request: missing term")
            types = params.get("types", "songs,albums,artists,playlists")
            if isinstance(types, list):
                types = ",".join(types)
            types = [t.strip() for t in str(types).split(",") if t.strip()]
            limit = _int(params, "limit", 5, 1, 25)
            words = term.split()

            def hit(*fields):
                hay = " ".join(fields).lower()
                return all(w in hay for w in words)

            results, order = {}, []
            pools = {
                "songs": [lib.song_res(s) for s, v in lib.songs.items() if hit(v["name"], v["artist"], v["album"])],
                "albums": [lib.album_res(a) for a, v in lib.albums.items() if hit(v["name"], v["artist"])],
                "artists": [lib.artist_res(a) for a, v in lib.artists.items() if hit(v["name"])],
                "playlists": [lib.playlist_res(p) for p, v in lib.catalog_playlists.items() if hit(v["name"])],
                "stations": [lib.station_res(r) for r, v in lib.stations.items() if hit(v)],
            }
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
        mm = re.fullmatch(r"artists/([^/]+)(/view/(similar-artists|top-songs))?", rest)
        if mm:
            arid = mm.group(1)
            if arid not in lib.artists:
                raise ApiError("404 Not Found: artist %s" % arid)
            view = mm.group(3)
            href = "/v1/catalog/%s/%s" % (sf, rest)
            if view is None:
                return {"data": [lib.artist_res(arid)]}
            if view == "top-songs":
                songs = sorted((s for s, v in lib.songs.items() if v["artistId"] == arid),
                               key=lambda s: -lib.popularity[s])
                out = _page([lib.song_res(s) for s in songs], params, href, 10, 20)
                out["attributes"] = {"title": "Top Songs"}
                return out
            g = set(lib.artists[arid]["genres"])
            others = sorted((a for a in lib.artists if a != arid),
                            key=lambda a: (-len(g & set(lib.artists[a]["genres"])), a))
            out = _page([lib.artist_res(a) for a in others], params, href, 10, 20)
            out["attributes"] = {"title": "Similar Artists"}
            return out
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
        items = [lib.lib_album_res(a) for a in lib.lib_album_ids[:6]] + \
                [lib.lib_playlist_res(p) for p in lib.library_playlists] + \
                [lib.album_res(a) for a in list(lib.albums)[-4:]]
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
    if path == "/v1/me/history/heavy-rotation":
        items = [lib.album_res(a) for a in list(lib.albums)[:6]] + \
                [lib.playlist_res(p) for p in list(lib.catalog_playlists)[:2]]
        return _page(items, params, path, 10, 25)
    if path == "/v1/me/recommendations":
        groups = [
            ("6-mockMadeForYou", "Made for You", ["playlists"],
             [lib.playlist_res(p) for p in lib.catalog_playlists]),
            ("6-mockRecentlyPlayed", "Recently Played", ["albums"],
             [lib.album_res(a) for a in list(lib.albums)[:5]]),
            ("6-mockNewReleases", "New Releases for You", ["albums"],
             [lib.album_res(a) for a in list(lib.albums)[-6:]]),
            ("6-mockStations", "Stations for You", ["stations"],
             [lib.station_res(r) for r in lib.stations]),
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
                "url": a["url"]}

    def set_state(self, s):
        if s != self.state:
            self.state = s
            event("state", state=s)

    def emit_time(self):
        self.last_time_emit = time.monotonic()
        event("time", position=round(self.t, 3), duration=self.dur())

    def emit_queue(self):
        event("queue", position=self.pos, length=len(self.queue))

    def go(self, idx, play=True):
        self.pos = idx
        self.t = 0.0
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

    def finish(self):
        self.t = self.dur()
        self.emit_time()
        self.set_state("ended")
        self.set_state("completed")
        event("item", item=None)

    def advance(self, auto):
        if auto and self.repeat == 1:
            self.t = 0.0
            self.emit_time()
            return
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
        elif time.monotonic() - self.last_time_emit >= 0.24:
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
        return mock_api(self.lib, path, req.get("params"), self.authorized)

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
            sid = ids[0]
            if sid in lib.stations:
                q = self.station_songs(10)
            elif sid.startswith("ra.") and lib.to_catalog_song(sid[3:]):
                seed = lib.to_catalog_song(sid[3:])
                q = [seed] + self.station_songs(9, {seed})
            else:
                raise ApiError("station not found: %s" % sid)
        else:
            raise ApiError("unknown queue kind: %s" % kind)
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
        self.go(start)
        return {}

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
        self.set_state("seeking")
        self.t = max(0.0, min(p, self.dur()))
        self.set_state(prev if prev != "seeking" else "playing")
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


def run_mock(speed, authorized, quality="high"):
    lib = MockLibrary("us")
    player = MockPlayer(lib, speed=speed, authorized=authorized)
    player.quality = quality
    q = queue.Queue()
    start_stdin_thread(q.put, lambda: q.put(None))
    stop = threading.Event()

    def on_signal(*_):
        stop.set()
        q.put(None)

    signal.signal(signal.SIGTERM, on_signal)
    signal.signal(signal.SIGINT, on_signal)
    event("ready", authorized=authorized, storefront=lib.sf, version="mock-" + ENGINE_VERSION,
          quality=player.quality)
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
        return run_mock(max(0.01, args.speed), not args.unauthorized, playback_quality(mcfg))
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
