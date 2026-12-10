# amlite — architecture & contracts

Lightweight Apple Music client for Linux.

```
┌──────────────────────────────┐   JSON lines over stdin/stdout   ┌───────────────────────────┐
│ amlite (Rust, GTK4/libadwaita│ ───────────────────────────────▶ │ engine/engine.py           │
│ UI in Blueprint)             │ ◀─────────────────────────────── │ PySide6 QtWebEngine,       │
│  - src/ui/*      (UI)        │                                  │ windowless (offscreen),    │
│  - src/engine.rs (client)    │                                  │ MusicKit JS v3 + Widevine  │
│  - src/mpris.rs              │                                  │ Only window it ever shows: │
│  - src/discord.rs            │                                  │ the Apple ID login popup.  │
│  - src/lastfm.rs             │                                  └───────────────────────────┘
│  - src/lyrics.rs             │
│  - src/recommender.rs        │
│  - src/history.rs            │
│  - src/config.rs             │
└──────────────────────────────┘
```

Apple Music audio is DRM-protected (Widevine on Linux). We never decrypt anything
ourselves; MusicKit JS in QtWebEngine with the system Widevine CDM does playback.
Probe result (2026-12-10): QtWebEngine 6.10.2 offscreen → Widevine OK, MSE AAC OK,
secure context on `https://amlite.app/` base URL OK.

## Paths

- Config: `~/.config/amlite/config.toml` (shared by Rust + engine)
- Data:   `~/.local/share/amlite/` (`engine-profile/` = QtWebEngine persistent profile,
  `history.json` = play history for recommender, `lastfm-session` = session key)

## config.toml

```toml
[apple]
developer_token = ""          # option A: paste a MusicKit developer token (JWT)
team_id = ""                  # option B: sign our own token from an Apple Developer key
key_id = ""
private_key_path = ""         # path to AuthKey_XXXX.p8
origin = "https://amlite.app/" # base URL the engine page is loaded under
storefront = ""               # override; empty = from account

[engine]
python = "python3"
widevine_path = ""            # empty = auto-detect (Chrome, Cider, chromium)

[playback]
autoplay = "mix"              # "off" | "apple" | "mix"
quality = "high"              # "high" (256 kbps AAC) | "standard" (64 kbps AAC); unknown = high

[discord]
enabled = false
client_id = ""                # your own Discord application id

[lastfm]
enabled = false
api_key = ""
api_secret = ""
username = ""
```

## Engine protocol (newline-delimited JSON, UTF-8)

Rust → engine (stdin). Every request has an integer `id`; engine always answers with
exactly one response line `{"id":N,"ok":true,"data":...}` or `{"id":N,"ok":false,"error":"msg"}`.

| cmd | fields | data in response |
|---|---|---|
| `api` | `path` (may contain `{{storefrontId}}`), `params` (object, optional) | raw JSON body from Apple API |
| `authorize` | – | `{"authorized":bool}` (shows login window if needed) |
| `unauthorize` | – | `{}` |
| `setQueue` | `kind`: `song`\|`songs`\|`album`\|`playlist`\|`station`, `ids`: [string], `startIndex` (int, opt), `shuffle` (bool, opt) | `{}` starts playing |
| `play` / `pause` / `toggle` / `next` / `previous` / `stop` | – | `{}` |
| `seek` | `position` (seconds, float) | `{}` |
| `volume` | `value` 0.0–1.0 | `{}` |
| `playNext` / `playLater` | `ids`: [song ids] | `{}` |
| `changeToIndex` | `index` (int, queue index) | `{}` |
| `setAutoplay` | `on` (bool) — MusicKit's own autoplay ("apple" mode) | `{}` |
| `setQuality` | `quality`: `high` (256 kbps) \| `standard` (64 kbps) — sets `music.bitrate`; applies from the next item | `{"quality":...}` |
| `setRepeat` | `mode` 0 none / 1 one / 2 all | `{}` |
| `setShuffle` | `on` | `{}` |
| `getQueue` | – | `{"position":int,"items":[Item]}` |
| `quit` | – | `{}` then exits |

Engine → Rust unsolicited events (`{"event":...}`):

| event | fields |
|---|---|
| `ready` | `authorized` bool, `storefront` string, `version` (MusicKit version), `quality` (`high`\|`standard`, current `music.bitrate`; absent in signed-out mode) |
| `auth` | `authorized` bool |
| `state` | `state`: `none`\|`loading`\|`playing`\|`paused`\|`stopped`\|`ended`\|`waiting`\|`seeking`\|`completed` |
| `time` | `position` (s, float), `duration` (s, float) — at most ~4 Hz |
| `item` | `item`: Item or null (now playing changed) |
| `queue` | `position` int, `length` int |
| `volume` | `value` float |
| `error` | `message` string, `fatal` bool |
| `log` | `message` (debug) |

`Item` = `{"id","type","name","artist","album","artworkUrl" (template with {w}x{h}),
"durationMs","isrc","genres":[...],"artistId","albumId","url"}` — missing fields omitted/null.

Engine logs go to stderr only; stdout is protocol only.

## Developer token resolution (engine)

1. `[apple].developer_token` if non-empty.
2. Else if team_id+key_id+private_key_path: sign ES256 JWT (iss=team_id, kid=key_id,
   iat=now, exp=now+180 days, header alg ES256) with `cryptography`, cache to
   `~/.local/share/amlite/devtoken` until 1 day before exp.
3. Else emit `{"event":"error","fatal":true,"message":"no developer token configured ..."}`.

## Rust module contracts (crate `amlite`, all plain sync code unless noted)

- `config.rs`: `Config::load() -> Config` (defaults if missing; writes a commented default
  file on first run), `Config::save()`, `config_dir()`, `data_dir()`.
- `history.rs`: `History::load()`, `record_play(&TrackInfo, played_secs, completed: bool)`,
  `record_skip(&TrackInfo, at_secs)`, `recent_ids(n)`, `artist_affinity(artist) -> f32`,
  `save()`. JSON on disk.
- `recommender.rs`: pure scoring; `Candidate{id,name,artist,artist_id,genres,isrc}`;
  `fn rank(seed:&TrackInfo, cands:Vec<Candidate>, hist:&History, n:usize, rng_seed:u64) -> Vec<Candidate>`
  plus `fn candidate_requests(seed) -> Vec<String>` (API paths to fetch candidates) and
  `fn parse_candidates(json) -> Vec<Candidate>`.
- `lyrics.rs`: `Lyrics{synced:bool, lines:Vec<Line{start_ms,end_ms,text}>}`;
  `parse_ttml(&str)`, `parse_lrc(&str)`, `fetch_lrclib(artist,title,album,duration_s) -> Option<Lyrics>` (blocking, ureq),
  `Lyrics::line_at(ms) -> Option<usize>`.
- `lastfm.rs`: blocking: `LastFm::new(cfg)`, `authenticate(password)` (auth.getMobileSession),
  `now_playing(&TrackInfo)`, `scrobble(&TrackInfo, started_unix)`. Scrobble rule: >30 s track and
  played ≥ min(50 %, 240 s).
- `discord.rs`: `Discord::new(client_id)`, `set(&TrackInfo, position, playing)`, `clear()`; never panics if Discord isn't running (reconnect lazily).
- `mpris.rs`: `org.mpris.MediaPlayer2.amlite` via `mpris-server`; runs on glib main loop;
  property changes/signals are applied in order by one task. A track change emits `Metadata`
  then `Seeked(0)`; position jumps > 2 s emit `Seeked`. `xesam:asText` = the track's full plain
  lyrics (key omitted when there are none). Forwards Play/Pause/PlayPause/Stop/Next/Previous/
  Seek/SetPosition/Volume/Shuffle/LoopStatus as an `MprisCmd` over async_channel.
- `traylyric.rs`: pushes the live synced line (with word timings + `positionMs` ≤ 4 Hz) to
  `org.gnome.Shell.TrayLyric.UpdateLyric` (GNOME Dynamic Music Pill), sender `"amlite"`;
  `""` on track change / stop / end of lyrics. Watches the name; silent when absent.
- `TrackInfo` (in `src/model.rs`): `{id,name,artist,album,artwork_url,duration_ms,isrc,genres,artist_id,album_id}` with `from_item(&serde_json::Value)`.

## Engine implementation notes (engine/engine.py)

Run: `python3 -I engine/engine.py` (real) or `python3 -I engine/engine.py --mock [--speed N] [--unauthorized]`.
Tests: `python3 -I engine/test_engine.py [-k name]` (`AMLITE_SKIP_REAL=1` skips QtWebEngine tests).

Clarifications of the protocol above (additive, no semantic changes):

- **Startup ordering**: requests sent before `ready` are queued and answered once MusicKit is
  configured. The real engine validates the developer token with one `GET /v1/storefronts/{sf}`
  before `ready`; `ready` is followed by a `volume` event with the current volume.
- **Fatal errors** (no token, config parse error, musickit.js unreachable, token rejected,
  renderer crash): engine emits `{"event":"error","fatal":true,...}` once, then **stays alive**,
  answering every request (including queued ones) with `ok:false` and the fatal message.
  It exits (code 0) on `quit`, stdin EOF, or SIGTERM/SIGINT. Rust should restart it after a config change.
- **Malformed input**: a line that isn't JSON, or lacks an integer `id`, yields a non-fatal
  `error` event (no response possible). Unknown `cmd` → `ok:false`.
- **Timeouts**: every command is answered within 60 s (`authorize`: 10 min) — a stuck MusicKit
  promise becomes `ok:false "... timed out"`.
- **Item**: may carry an extra optional `catalogId` (library items, `i.xxx` ids, whose catalog id differs).
  `artworkUrl` has `{c}`/`{f}` normalised to `bb`/`jpg`, leaving only `{w}x{h}`.
- **State**: MusicKit `stalled` is reported as `waiting`. When the queue runs out, `state` →
  `ended`/`completed` and (mock) `item: null`.
- **Audio quality**: `[playback].quality` is passed to `MusicKit.configure({bitrate})` (and re-applied
  after configure, since MusicKit may pick its own from `navigator.connection.downlink`); `setQuality`
  changes `music.bitrate` at runtime. MusicKit JS v3 has only `MusicKit.PlaybackBitrate`
  `{STANDARD: 64, HIGH: 256}`: when preparing an item it picks the asset flavor
  (`…:ctrp256`/`ctrp64`) with bitrate ≤ `music.bitrate`, or the lowest/highest HLS bandwidth, so
  the change applies from the next item, not mid-song. Its key systems only request
  `audio/mp4;codecs="mp4a.40.2"` (AAC-LC); `LOSSLESS`/`HIGH_RESOLUTION_LOSSLESS`/`SPATIAL` exist only
  as preference enums and never select a stream, so the web player can't do Lossless or Dolby Atmos.
  Verified 2026-12-11 (sandbox, signed out, MusicKit 3.2646.0): `configure` with 64 → `music.bitrate`
  64, `setQuality high` → 256 and back.
- **Non-fatal startup error** if no Widevine CDM is found (playback will fail, API still works).
- Env: `AMLITE_DEBUG=1` (page console → stderr), `AMLITE_ENGINE_GPU=1` (don't pass `--disable-gpu` and don't set the lean Qt env below).
  Paths honour `XDG_CONFIG_HOME`/`XDG_DATA_HOME`/`XDG_CACHE_HOME` (HTTP cache → `~/.cache/amlite/engine-cache`, 32 MiB).
- `python3 -I engine/engine.py --probe-media` runs the real engine setup (same flags, env, profile,
  origin) on a probe page and prints one JSON line: `mseAac`, `mediaKeys`, `widevine` (CDM produced a
  license request), and with `AMLITE_PROBE_AAC=<fragmented .mp4>` also `aacPlayback` (MSE AAC played).
  Run it after touching Chromium flags or Qt env.
- **Engine memory** (PSS, MusicKit page loaded, headless mutter, 2026-12-10): was ~289 MB over
  5 processes (browser 179, zygotes 22+15+4, renderer 68); now ~195 MB in one process. Where it went:
  - Qt env (forced unless `AMLITE_ENGINE_GPU=1`): `QT_QUICK_BACKEND=software`,
    `QT_WAYLAND_CLIENT_BUFFER_INTEGRATION=none`, `VK_ICD_FILENAMES`/`VK_DRIVER_FILES` → nonexistent
    (Qt probed every Vulkan ICD → radeon → libLLVM 22 MB; EGL/nvidia/gallium ~25 MB),
    `QT_QPA_PLATFORMTHEME=gnome` (built-in, no libgtk-3). −65 MB. The login popup still renders (software).
  - `--single-process`: −25 MB. Widevine + MSE AAC verified. Costs: a renderer crash kills the engine
    (exit, Rust restarts), no renderer sandbox, PAC proxy scripts unsupported.
  - glibc `M_ARENA_MAX=2` + `malloc_trim(0)` every 30 s: −10 MB.
  - No measurable effect (rejected): `--enable-low-end-device-mode`, `--js-flags=--lite-mode` (also disables
    JIT), `--max-old-space-size` (would crash the whole engine at the cap), `--disable-features=...`,
    `--disable-extensions/--disable-component-update/--disable-dev-shm-usage`, site-isolation switches,
    QGuiApplication instead of QApplication (~1 MB). Not used: `MADV_PAGEOUT` (only swaps anon pages).
  - Floor: ~140 MB is clean file-backed pages, ~110 MB of it libQt6WebEngineCore code; a blank page in
    single-process QtWebEngine is already ~180 MB, so <120 MB isn't reachable with QtWebEngine.
- stdout is a private dup of fd 1; fd 1 itself is redirected to stderr so native libraries can't corrupt the stream.

Mock mode: deterministic fake catalog (7 artists, 14 albums, ~110 songs; catalog ids `16…` artists,
`17…` albums, `18…` songs; library songs `i.<catalogId>`, library albums `l.<albumId>`, library
playlists `p.Mock0001…`, catalog playlists `pl.mock…`, stations `ra.mock-1`, `ra.mock-2`, `ra.<songId>`).
Artwork templates point at placehold.co (needs network to render). Implements the API paths the UI
uses (search, library songs/albums/playlists(+tracks), catalog albums (with tracks)/songs/artists/
playlists, lyrics TTML, recent played, heavy rotation, similar artists, top songs, recommendations,
`/v1/me/storefront`); anything else → `ok:false "404 ..."`. `/v1/me/*` → `401` while signed out.
Time advances in real time × `--speed`; repeat/shuffle/autoplay/playNext/playLater behave like MusicKit.

## Sign-in & developer token sources (2026-12-10)

Token resolution order (engine `resolve_token`): `[apple].developer_token` → signed from
`team_id`/`key_id`/`private_key_path` → cached web-player token (`~/.local/share/amlite/webtoken`, 0600)
if `[apple].allow_web_token` (default true).

- No token → engine starts in **signed-out mode** (no Qt loaded) and emits
  `{"event":"ready","authorized":false,"needsToken":true,"webTokenAllowed":bool}`.
  Only `fetchToken` and `quit` do anything; other requests answer `ok:false "signed out …"`.
- `fetchToken` (user clicked "Sign in with Apple"): downloads the music.apple.com web player,
  takes the JWT its bundle passes to `MusicKit.configure({developerToken})`, caches it, answers
  `{"restart":true}`. The app then restarts the engine.
- With a web token the page is loaded under `https://music.apple.com/` (the token carries
  `root_https_origin: ["apple.com"]`); the configured `origin` is used for own tokens only.
- If Apple rejects a web token (rotated/expired) the engine deletes the cache and emits
  `{"event":"error","fatal":true,"code":"token_rejected"}`; the app shows the sign-in page again.
- The app's sign-in state machine (`ui.rs` `authorize`/`continue_signin`) survives engine restarts:
  fetchToken → restart → `authorize` (Apple's own sign-in window at idmsa.apple.com) → signed in.

Verified live (sandboxed config): token fetched, real catalog search returned results, the login
popup loads idmsa.apple.com. Completing an Apple ID sign-in needs the user.
