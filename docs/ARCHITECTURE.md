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
- Data:   `~/.local/share/amlite/` (all private, 0600 where it holds secrets):
  `engine-profile/` = QtWebEngine persistent profile (cookies, localStorage),
  `session.json` = backup of MusicKit's `music.*` localStorage entries (signed-in session),
  `webtoken` = cached web-player developer token, `devtoken` = token signed from a `.p8` key,
  `history.json` = play history for the recommender, `lastfm-session` = Last.fm session key
- Cache:  `~/.cache/amlite/` (`art/` artwork, `engine-cache/` HTTP cache, 32 MiB)

## config.toml

```toml
[apple]
allow_web_token = true        # no token below? sign-in fetches the music.apple.com web player's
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
crossfade = 6                 # seconds of fade between songs, 0 = off; clamped 0–12; missing/invalid = 6

[ui]
low_memory = true             # GTK cairo renderer: ~50–100 MB less RAM, a bit more CPU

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
Apple API errors carry the HTTP status in the message (`… 404 …`; mock: `"404 Not Found: …"`),
e.g. `GET /v1/me/ratings/songs/{id}` of an unrated song.

| cmd | fields | data in response |
|---|---|---|
| `api` | `path` (may contain `{{storefrontId}}`), `params` (object, optional), `method` (`GET` default \| `POST` \| `PUT` \| `DELETE`, case-insensitive), `body` (JSON object, optional; `null` = none) | parsed JSON body from Apple API; `{}` for an empty body (202/204) |
| `authorize` | – | `{"authorized":bool}` (shows Apple's sign-in window if needed) |
| `fetchToken` | – (signed-out mode only) | `{"restart":true}` after caching the web-player token; the app restarts the engine |
| `unauthorize` | – | `{}` |
| `setQueue` | `kind`: `song`\|`songs`\|`album`\|`playlist`\|`station`, `ids`: [string], `startIndex` (int, opt), `shuffle` (bool, opt), `startTime` (seconds ≥ 0, opt: the first item starts there), `paused` (bool, opt: prepare the queue without playing — session resume) | `{}` starts playing (unless `paused`) |
| `startStation` | `kind`: `song`\|`artist`\|`album`\|`playlist`, `ids`: [string] (first id is the seed; `itemId` string also accepted). **Not `id`**: that is the request id | `{}` plays a station seeded from the item |
| `play` / `pause` / `toggle` / `next` / `previous` / `stop` | – | `{}` |
| `seek` | `position` (seconds, float) | `{}` |
| `volume` | `value` 0.0–1.0 | `{}` |
| `playNext` / `playLater` | `ids`: [song ids] | `{}` |
| `changeToIndex` | `index` (int, queue index) | `{}` |
| `removeFromQueue` | `index` (int, `getQueue` position) — not the current item | `{}`, then a `queue` event |
| `moveInQueue` | `from`, `to` (ints, `getQueue` positions; `to` = the item's index after the move) — both must be *after* the current item | `{}`, then a `queue` event |
| `clearQueue` | – removes every item after the current one | `{}`, then a `queue` event |
| `setAutoplay` | `on` (bool) — MusicKit's own autoplay ("apple" mode) | `{}` |
| `setQuality` | `quality`: `high` (256 kbps) \| `standard` (64 kbps) — sets `music.bitrate`; applies from the next item | `{"quality":...}` |
| `setCrossfade` | `seconds` (number; clamped to 0–12, 0 = off; non-numbers → `ok:false`) | `{"seconds":<applied>}` |
| `setStopAfterCurrent` | `on` (bool) — sleep timer "end of song": don't mix into the next song | `{}` |
| `setRepeat` | `mode` 0 none / 1 one / 2 all | `{}` |
| `setShuffle` | `on` | `{}` |
| `getQueue` | – | `{"position":int,"items":[Item]}` |
| `quit` | – | `{}` then exits |

Engine → Rust unsolicited events (`{"event":...}`):

| event | fields |
|---|---|
| `ready` | `authorized` bool, `storefront` string, `version` (MusicKit version), `quality` (`high`\|`standard`, current `music.bitrate`; absent in signed-out mode), `crossfade` (seconds, float, from `[playback].crossfade`; absent in signed-out mode). Signed-out mode adds `needsToken: true`, `webTokenAllowed` bool |
| `auth` | `authorized` bool |
| `state` | `state`: `none`\|`loading`\|`playing`\|`paused`\|`stopped`\|`ended`\|`waiting`\|`seeking`\|`completed` |
| `time` | `position` (s, float), `duration` (s, float) — at most ~4 Hz |
| `item` | `item`: Item or null (now playing changed; may repeat with the same `id` when more fields became known, see "Item") |
| `queue` | `position` int, `length` int |
| `volume` | `value` float — the user's volume; never changes because of a crossfade |
| `error` | `message` string, `fatal` bool, optional `code` (`token_rejected`: the cached web token was dropped; sign in again) |
| `log` | `message` (debug) |

`Item` = `{"id","type","name","artist","album","artworkUrl" (template with {w}x{h}),
"durationMs","isrc","genres":[...],"artistId","albumId","url"}` — missing fields omitted/null.

Engine logs go to stderr only; stdout is protocol only.

## Developer token resolution (engine)

1. `[apple].developer_token` if non-empty.
2. Else if team_id+key_id+private_key_path: sign ES256 JWT (iss=team_id, kid=key_id,
   iat=now, exp=now+180 days, header alg ES256) with `cryptography`, cache to
   `~/.local/share/amlite/devtoken` until 1 day before exp.
3. Else, if `allow_web_token`, the cached web-player token (`webtoken`, valid > 1 day).
4. Else start in **signed-out mode** (no Qt loaded; see "Sign-in & developer token sources").

With a web-player token the page runs under `https://music.apple.com/` (the token's
`root_https_origin` is `apple.com`); own tokens use `[apple].origin`.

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
  then `Seeked(0)`; position jumps > 2 s emit `Seeked`. `xesam:asText` = the track's lyrics as
  enhanced LRC when synced, plain text otherwise (key omitted when there are none). Built on
  `LocalServer` with Root, Player, TrackList (queue; ids `/org/amlite/track/<id>`, `_2`… for
  repeats; GoTo/RemoveTrack/AddTrack) and Playlists (library playlists, `/org/amlite/playlist/<id>`).
  Forwards Play/Pause/PlayPause/Stop/Next/Previous/Seek/SetPosition/Volume/Shuffle/LoopStatus/
  Raise/Quit, OpenUri (Apple Music links), GoTo/Remove/AddSong and ActivatePlaylist as an
  `MprisCmd` over async_channel.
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
  For library items the real engine looks the catalog songs up (`GET /v1/catalog/{sf}/songs?ids=…`, one
  request per ≤ 300 new ids, on `queueItemsDidChange` and before answering `getQueue`) and then reports
  the catalog `albumId`/`artistId`/`url` instead of library ids (`l.…`/`r.…`). If the lookup finishes
  after the now-playing `item` event, a second `item` event with the same `id` and the catalog ids follows.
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
- **Mixing** (`[playback].crossfade` = N s, `setCrossfade`): a second MusicKit instance plays the
  last min(N, duration/8) s of the outgoing song while the main one moves on, so the songs overlap.
  Design, measurements and limits: [MIXING.md](MIXING.md). The rules below are the **fallback** used
  whenever mixing isn't possible: the last min(N, duration/3) s of a track fade out, and after an *automatic*
  advance the next item fades in over min(N, 3) s (equal-power curve). The page JS multiplies the
  user's volume onto the `<audio>`/`<video>` elements (MusicKit's `music.volume` reads `element.volume`
  and turns every `volumechange` into `playbackVolumeDidChange`; the engine filters its own writes, so
  `volume` events only report the user's volume and are de-duplicated). `cmd volume` sets the user's
  volume and the fade keeps applying on top of it. The fade is cancelled (element back to user volume)
  by `pause`/`toggle`→pause/`stop`/`seek` (a seek into the last N s starts a new fade from full volume
  over what is left; a seek back out restores it), by `next`/`previous`/`changeToIndex`/`setQueue`
  (the next item then starts at full volume) and at the end of the queue (`completed`). No fade-out with
  repeat-one; the end of the queue does fade out. A `HTMLMediaElement.prototype.play` hook re-applies
  the current gain so a fade-in starts silent even though MusicKit re-applies the user's volume to the
  player when an item starts. Fade ticks: 20 Hz in/near a fade, 4 Hz otherwise, only while playing.
  The mock implements the same rules (`MockPlayer.effective_volume()`), driven by mock time.
- **`api` writes**: `music.api.music(path, params, {fetchOptions: {method, body: JSON.stringify(body),
  headers: {"Content-Type": "application/json"}}})` (MusicKit's `APISession.request`; its fetch options are
  merged over the session's auth headers, query `params` are appended for every method). The response's
  `data` is the parsed JSON, `undefined` for an empty body → the engine answers `{}`. MusicKit's
  `MKError.responseError` keeps the `Response` in `e.data`; the engine adds `HTTP <status>` to the message.
- **Queue editing** (`removeFromQueue`/`moveInQueue`/`clearQueue`): MusicKit JS v3 has no public API. The
  engine uses the v3 `Queue` object (`music.queue`): `spliceQueueItems(start, deleteCount, queueItems)`
  splices `_queueItems` (`QueueItem {item, isAutoplay}`) and `_itemIDs` together and publishes
  `queueModified` (the `Shuffler` updates its unshuffled order) and `queueItemsDidChange` (the serial
  controller re-prepares `queue.nextPlayableItem`; skip and the natural end of a track use
  `queue.nextPlayableItemIndex`, so playback follows the new order). `splice()` (MediaItems) is the fallback.
  Neither moves `queue.position`, so removing an already-played item also decrements `_position`. Only items
  after the current one can be moved (a removed item that MusicKit had pre-buffered for a seamless
  transition is dropped when it moves on: `getManifestForItem` sees the mismatch and loads the right item).
  With MusicKit's autoplay on, `clearQueue` may be followed by autoplay tracks being appended again.
  Verified against Apple's live musickit.js (3.2646.0, `test_real_musickit_internals`, dummy token, no
  playback): splice/move/clear results, `_itemIDs` kept in sync, `nextPlayableItem` follows the edit,
  `queueItemsDidChange` published. Not verified with real playback (needs an account).
- **Stations** (`startStation`): `song` → `music.setStationQueue({song})` (MusicKit POSTs
  `/v1/me/stations/continuous` seeded with the song, then `setQueue({item: station})`); `artist` → the
  catalog artist's `relationships.station` (`GET artists/{id}?include=station`) via `setQueue({station})`,
  falling back to `setStationQueue({artist})` (which MusicKit posts as a *song* seed); `album`/`playlist` →
  up to 10 of its songs (library or catalog `…/tracks`) seed `music.services.itemLoader.createAutoplayStation`
  (the same call MusicKit's autoplay uses; `setStationQueue` rejects albums/playlists), then
  `setQueue({item: station})`. Verified only against the stub; real responses need a signed-in account.
- **`setQueue` `startTime` / `paused`**: MusicKit's own `setQueue({startTime})` stores the start time for
  `queue.nextPlayableItem`, which is the item *after* `startWith` once `startWith` is given, so the engine
  never passes it: it calls `setQueue({…, startPlaying: false})` and puts `{startTime}` into
  `music._mediaItemPlayback.playOptions` (a `Map` id → options that `changeToMediaAtIndex` and the player
  read when the item starts; fallback: `seekToTime` once it plays). `paused: true` also sets
  `startWith: 0` when no `startIndex` is given and does not call `play()`; MusicKit then has no
  `nowPlayingItem`, so the engine itself emits `item` (the item `play` will start), `queue`,
  `state: "paused"` and `time {position: startTime}`. `play`/`toggle` start it at `startTime`; `seek`
  before that only moves the start time (and emits `time`); skipping away drops the stored start time.
- **Sound Check / EQ**: MusicKit JS v3 has no loudness normalisation, Sound Check or EQ (no gain/loudness
  fields, no Web Audio use) and the API exposes no per-track loudness, so Sound Check isn't possible.
  An EQ via Web Audio (`createMediaElementSource` on MusicKit's `<audio>` → `BiquadFilterNode`s) looks
  possible: in QtWebEngine 6.10, MSE audio encrypted with ClearKey (`cenc`) is audible through a
  `MediaElementAudioSourceNode` and `element.volume` still applies (crossfade unaffected). Widevine audio is
  decrypt-only on desktop and decoded by Chromium like ClearKey, but this is not verified with real Apple
  Music playback; not implemented (rerouting is permanent per element, so if it were silenced all playback
  would be).
- **Non-fatal startup error** if no Widevine CDM is found (playback will fail, API still works).
- Env: `AMLITE_MUSICKIT_URL` (test hook: load MusicKit from this URL instead of Apple's CDN; the tests
  use a `data:` URL with a stub MusicKit to run the crossfade, queue-editing, station and resume JS in
  QtWebEngine), `AMLITE_DEBUG=1` (page console → stderr), `AMLITE_ENGINE_GPU=1` (don't pass `--disable-gpu` and don't set the lean Qt env below).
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

Mock mode: deterministic fake catalog (7 artists, 14 albums + 10 singles (`1790…`, one new song
`1890…` each, 2026 release dates), ~120 songs; catalog ids `16…` artists, `17…` albums, `18…` songs;
library songs `i.<catalogId>`, library albums `l.<albumId>`, library playlists `p.Mock0001…`, catalog
playlists `pl.mock0000000001…0018` (0004 and 0015–0018 are `personal-mix`), stations `ra.mock-1`,
`ra.mock-2`, live `ra.mock-live-1…3`, personal `ra.u-mock-personal`, genre stations `ra.mock-g<n>-<k>`,
artist stations `ra.<artistId>`, song stations `ra.<songId>`; all playable with `setQueue` kind `station`).
Artwork templates point at placehold.co (needs network to render). Implements the API paths the UI
uses (search, library songs/albums/playlists(+tracks), catalog albums (with tracks)/songs/artists/
playlists, lyrics TTML, recent played, heavy rotation, similar artists, top songs, recommendations,
`/v1/me/storefront`); anything else → `ok:false "404 ..."`. `/v1/me/*` → `401` while signed out.
A query string in `path` (e.g. a `next` href) is merged into `params` (explicit params win).
Browse endpoints, shaped like Apple's:
- `GET /v1/catalog/{sf}/charts` — `types` (required; comma list of `songs`,`albums`,`playlists`),
  `genre` (genre id; `34`/absent = all, a parent genre includes its sub-genres), `limit` (default 20,
  max 200), `offset`, `chart` (only `most-played`) → `{"results":{"songs":[{"chart":"most-played",
  "name":"Top Songs","orderId","href","data":[...],"next"?}],"albums":[…"Top Albums"…],
  "playlists":[…"Top Playlists"…]},"meta":{"results":{"order":[...]}}}` (only requested types).
- `GET /v1/catalog/{sf}/genres` (optional `ids`) and `/genres/{id}` → `{"data":[{"id":"34","type":"genres",
  "attributes":{"name":"Music","chartLabel"}}, {"id":"14",…{"name":"Pop","parentId":"34","parentName":"Music"}}…]}`
  covering every mock genre (Pop 14, Alternative 20 › Indie Rock 1004 / Shoegaze 1238, R&B/Soul 15,
  Electronic 7 › Synthwave 1239, Dance 17, Singer/Songwriter 10, Folk 1289).
- Catalog playlists look Apple-curated: `curatorName` "Apple Music", `playlistType` `editorial`
  (13 of them, incl. two chart playlists `isChart: true`, "Top 25: Mockville"/"Top 100: Global Mock") or
  `personal-mix` ("Made For You: Discovery Mix"), `description{short,standard}`, `editorialNotes`,
  artwork, `relationships.curator`; `GET /v1/catalog/{sf}/playlists/{id}` (tracks included) and
  `/playlists?ids=…`.
- Mock queue items always use catalog song ids (library `i.…` ids are resolved), so their `albumId`
  is a catalog album id that `GET /v1/catalog/{sf}/albums/{id}` serves.
- Artists: `GET /v1/catalog/{sf}/artists/{id}` (attributes `name`, `genreNames`, `artwork`,
  `editorialNotes.short`, `url`) with `views=top-songs,full-albums,singles,similar-artists,latest-release`
  → `data[0].views.<name> = {href, attributes:{title}, data, next?}` (`limit[views]` pages them; unknown
  view → 400), `include=albums` (full album resources), `include=station` (`relationships.station`,
  `ra.<artistId>`), `include=genres`; `GET …/artists/{id}/view/<name>` (same object, `limit`/`offset`);
  `GET …/artists?ids=`.
- Search: `with=topResults` adds `results.top.data` (mixed artists/songs/albums/playlists/stations, `top`
  first in `meta.results.order`). `GET /v1/catalog/{sf}/search/suggestions` (`term`, `kinds` =
  `terms`,`topResults`, `types`, `limit`) → `{"results":{"suggestions":[{"kind":"terms","searchTerm",
  "displayTerm"},{"kind":"topResults","content":{resource}}]}}`.
- Radio: `GET /v1/catalog/{sf}/stations` with `filter[featured]=apple-music-live-radio` (3 stations,
  `isLive: true`), `filter[identity]=personal` (the user's station; 401 signed out) or `ids=`;
  `/stations/{id}`; `/station-genres` (`station-genres` resources) and `/station-genres/{id}/stations`.
  Station attributes: `name`, `isLive`, `artwork`, `editorialNotes{name,short,tagline}`, `playParams`
  (`kind: radioStation`), `url`.
- Library writes (signed in): `POST /v1/me/library?ids[songs]=…&ids[albums]=…&ids[playlists]=…` → `{}`
  (Apple: 202); songs and the albums' tracks join `library/songs`, their albums `library/albums`, catalog
  playlists become library playlists (`hasCatalog: true`, `playParams.globalId`, not editable); added
  albums/playlists lead `library/recently-added`. `POST /v1/me/library/playlists` with body
  `{"attributes":{"name","description"},"relationships":{"tracks":{"data":[{"id","type"}]}}}` → `{"data":
  [library-playlist]}` (201). `POST /v1/me/library/playlists/{id}/tracks` body `{"data":[{"id","type":
  "songs"|"library-songs"}]}` → `{}` (204). Bad bodies → 400, unknown ids → 404.
- Ratings: `GET|PUT|DELETE /v1/me/ratings/{songs|albums|playlists|library-songs|library-albums|library-playlists}/{id}`;
  PUT body `{"type":"rating","attributes":{"value":1|-1}}` → `{"data":[{"id","type":"ratings","attributes":
  {"value"}}]}`; GET of an unrated item → `404`; DELETE → `{}`. `GET /v1/me/ratings/{type}?ids=…` lists.
- Any other method/path combination → `405`/`404`; writes outside `/v1/me/` → 405.
- `GET /v1/me/recent/played` (and `/recent/radio-stations`): recently played albums / playlists /
  stations, newest first; starting an album/playlist/station (`setQueue`, `startStation`) moves it to the front.
- `GET /v1/me/recommendations`: "Made for You" (the personal mixes) first, then "Recently Played",
  "New Releases for You", "Because You Listened to …", "Stations for You", "Top Picks for You".
- Commands: `startStation` queues 10 songs (song/artist stations start with the seed / one of the artist's
  songs; album/playlist stations draw from the same genres); `removeFromQueue`/`moveInQueue`/`clearQueue`
  follow the real engine's rules (unshuffle keeps edits); `setQueue` `startTime`/`paused` as above.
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

## Session persistence (2026-12-11)

MusicKit stores the signed-in session in `localStorage` (`music.<id>.media-user-token`, …).
Chromium commits localStorage lazily, so:

- engine teardown pumps the Qt event loop (400 ms after deleting the page, 400 ms after the
  profile) so storage is written;
- the Rust side restarts/stops the engine asynchronously and gives it up to 5 s
  (`EXIT_GRACE` in `src/engine.rs`) to exit before killing it — a new engine never opens the
  profile while the old one still holds it;
- as a backup the page reports MusicKit's `music.*` entries after sign-in and on every
  `authorizationStatusDidChange`; the engine writes them to `session.json` (0600; deleted on
  sign-out) and restores them into localStorage before `MusicKit.configure` on the next start.

After a successful sign-in the app restarts the engine once: Apple's sign-in page leaves
~100 MB behind, and the fresh engine reloads the saved session.

## Sign-in popup quirks (QtWebEngine)

- A windowless opener gives `window.open()` popups a 0×0 viewport (blank sign-in, ~900 MB
  layout blow-up). The engine attaches a never-shown 1×1 `QWebEngineView` to its page when
  `authorize` starts.
- QtWebEngine exposes WebAuthn, but `PublicKeyCredential.isConditionalMediationAvailable()`
  etc. never settle; Apple's widget awaits them and hangs after the e-mail step. The engine
  injects `NO_WEBAUTHN_JS` into every frame (hides passkeys → Apple's password flow).
- Chromium's own MPRIS player for the engine is disabled
  (`--disable-features=HardwareMediaKeyHandling,MediaSessionService`).

## Media controls: MPRIS and TrayLyric

- `src/mpris.rs` — `org.mpris.MediaPlayer2.amlite` (mpris-server, glib main loop). All
  property changes go through one ordered queue. On a new track: Metadata (new trackid,
  length), then `Seeked(0)` and Position 0; `Seeked` also on any jump > 2 s. `xesam:asText`
  holds the track's lyrics, word-timed LRC when synced (omitted when none). Engine states map to
  Playing / Paused / Stopped; Shuffle and LoopStatus are wired both ways. The queue is mirrored
  to `TrackList` on every engine `queue` event, library playlists to `Playlists`; Loved and
  play count of the current track come from Apple ratings and the local history.
- `src/traylyric.rs` — pushes the live synced line to the Dynamic Music Pill via
  `org.gnome.Shell.TrayLyric.UpdateLyric(json)` (`{content, time, sender:"amlite", words?,
  positionMs?}`); watches the bus name, sends nothing when absent or paused, `""` on
  track change/stop, `♪` during instrumental gaps.

## Packaging

- `scripts/build-deb.sh` → `dist/amlite_<version>_<arch>.deb`: stripped binary
  (`/usr/bin/amlite`), engine (`/usr/share/amlite/engine/engine.py`, found via
  `<exe>/../share/amlite/engine`), desktop file, icon, docs. Library dependencies come from
  `dpkg-shlibdeps`; the PySide6 QtWebEngine modules are listed explicitly.
- `scripts/install.sh` installs the newest `.deb` with `apt` (resolves dependencies);
  `--rebuild`, `--uninstall`.

## Testing

| What | How |
|---|---|
| Rust unit/integration | `cargo test` (MPRIS/TrayLyric on a private `dbus-daemon`, `tests/common`) |
| Engine protocol | `python3 -I engine/test_engine.py` (mock + real QtWebEngine, isolated XDG dirs) |
| GUI | `scripts/headless-tour.sh <dir>` — isolated headless mutter + `dbus-run-session`, mock engine, screenshots; `AMLITE_TOUR_SIGNIN=1 AMLITE_MOCK_ARGS=--no-token` for the sign-in flow |
| DRM/AAC | `engine.py --probe-media` (Widevine MediaKeys + license request, MSE AAC, optional real playback with `AMLITE_PROBE_AAC`) |
| Sign-in page | `QTWEBENGINE_REMOTE_DEBUGGING=127.0.0.1:<port>` + a CDP client; `AMLITE_POPUP_SCRIPT`, `AMLITE_POPUP_SHOT` (debug) |

Never run tests that play audio on the user's real account (Apple allows one stream per
account); real-data UI checks use a copy of the session in a sandbox and read-only calls.
## UI testing (headless)

`scripts/headless-tour.sh <dir> [WxH]` runs the app in a private headless mutter + D-Bus session.
- default: mock page tour (screenshots); `AMLITE_TOUR_SIGNIN=1 AMLITE_MOCK_ARGS=--no-token`: sign-in flow.
- `AMLITE_TOUR_CLICKS=1`: click tour (`src/tour.rs` `run_clicks`) with **real pointer events** injected
  through mutter's `org.gnome.Mutter.RemoteDesktop` (relative motion, calibrated on the window's motion
  events; the target must be what `pick()` finds at that point). Checks every sidebar row, cards (open +
  hover play button), track rows, row menu, back, Load more, For You, search, queue and lyrics; prints
  `[tour] PASS/FAIL` lines.
- `AMLITE_TOUR_REAL=1` with `XDG_{CONFIG,DATA,CACHE}_HOME` pointing at a *copy* of a signed-in profile:
  the same click tour on a real account, engine in dry-run (`Engine::dry_run`): only `api`/`getQueue`/`quit`
  are sent; playback, queue and sign-in commands are logged and answered `{}` (one stream per account).

Mock also serves `/v1/me/library/recently-added` (library albums/playlists + catalog albums, max 25)
and `/v1/me/library/albums/l.<id>` (`include=tracks`, `/tracks`).
