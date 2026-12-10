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
| `setRepeat` | `mode` 0 none / 1 one / 2 all | `{}` |
| `setShuffle` | `on` | `{}` |
| `getQueue` | – | `{"position":int,"items":[Item]}` |
| `quit` | – | `{}` then exits |

Engine → Rust unsolicited events (`{"event":...}`):

| event | fields |
|---|---|
| `ready` | `authorized` bool, `storefront` string, `version` (MusicKit version) |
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
  exposes metadata incl. `xesam:asText` lyrics line if available; forwards
  Play/Pause/PlayPause/Next/Previous/Seek/SetPosition/Volume as an `MprisCmd` over async_channel.
- `TrackInfo` (in `src/model.rs`): `{id,name,artist,album,artwork_url,duration_ms,isrc,genres,artist_id,album_id}` with `from_item(&serde_json::Value)`.
