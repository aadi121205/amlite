# Progress

## 2026-12-10

### Done
- [x] Feasibility probe: QtWebEngine 6.10 offscreen. Widevine works, MSE AAC works
- [x] Architecture and engine protocol spec ([docs/ARCHITECTURE.md](docs/ARCHITECTURE.md))
- [x] Blueprint UI (main window layout, styling)
- [x] Rust engine client (spawns and talks to the hidden playback engine)
- [x] Integrations worker, art loader
- [x] Python playback engine (`engine/engine.py`)
  - Headless QtWebEngine running MusicKit JS v3 (3.2646 loads)
  - Widevine CDM auto-detect
  - Login profile persists between runs
  - ES256 developer-token signing from an Apple Developer `.p8` key
  - QWebChannel bridge between the page and the engine
  - `--mock` mode
- [x] Engine tests (`engine/test_engine.py`): 9/9 passing
  - Covered: mock protocol, playback, auto-advance
  - Real QtWebEngine with no token and with an invalid token (both fail cleanly)
- [x] Rust modules: config, history, recommender ("amlite Mix"), lyrics, lastfm, discord, mpris
  - Lyrics: TTML + LRC, with LRCLIB fallback
  - 55 unit tests + 4 integration tests passing (MPRIS tested on a real session bus)
- [x] Mix autoplay wiring (`src/autoplay.rs`)
- [x] **First working build** with all modules wired; clippy: 0 warnings
- [x] Headless GUI tour (`scripts/headless-tour.sh`)
  - Runs the app in mock mode inside an isolated headless mutter and saves screenshots
  - Pages checked: For You, Search, Albums grid, Playlists, Songs + playback, Queue, synced Lyrics (with highlighting), Settings
  - Mix autoplay topped a one-song queue up to 9 tracks
- [x] Fixed a RefCell double-borrow panic
- [x] Mock mode no longer writes real history or sends scrobbles
- [x] "Low-memory rendering" setting (`[ui] low_memory`), uses GTK's cairo renderer
- [x] **Sign in with Apple, no Apple Developer account needed**
  - With no token configured, the engine starts in a Qt-free signed-out mode
  - `fetchToken` reads the developer token that the music.apple.com web player passes to MusicKit
  - The token is cached with mode 0600 in `~/.local/share/amlite/webtoken`, then the engine restarts
  - The page runs under the `https://music.apple.com/` origin, and Apple's own sign-in window (idmsa.apple.com) opens
  - A rotated token (`token_rejected`) is dropped and fetched again on the next sign-in
  - Can be turned off with `[apple] allow_web_token = false` or the Settings switch
  - New sign-in page (Sign in with Apple, a progress spinner, a "Use my own developer token…" link) with a state machine that survives engine restarts
  - Verified live in a sandboxed config: token fetched, a real catalog search returned results, the login popup loads idmsa.apple.com
  - Mock sign-in tour passes (`AMLITE_TOUR_SIGNIN=1 AMLITE_MOCK_ARGS=--no-token scripts/headless-tour.sh`)
- [x] Engine memory cut by about 33%: ~289 MB down to ~195 MB PSS, single process
  - Qt software backends forced
  - Vulkan/EGL drivers kept from loading
  - `--single-process`
  - malloc tuning
  - Widevine + MSE AAC re-verified with `engine.py --probe-media`
- [x] Tests: 59 Rust tests, 10/10 engine tests (new: web token extraction, signed-out mode); clippy: 0 warnings

## 2026-12-11

### Done
- [x] **Fixed the blank Apple sign-in popup and the engine memory blowup**
  - Root cause: the engine page is windowless, so Chromium gave MusicKit's `window.open()` sign-in popup a 0×0 viewport
  - Apple's sign-in iframe rendered blank, and the broken layout pushed the engine to about 830–1000 MB
  - Fix: a 1×1 `QWebEngineView` that is never shown is attached to the engine page when sign-in starts
  - Apple's sign-in form now renders, and the popup adds about 95 MB instead of about 880 MB
- [x] After a successful sign-in the engine restarts, which frees the sign-in page's memory and reloads the saved session
- [x] Low-memory (cairo) UI rendering is now the default (`[ui] low_memory = true`)
  - UI uses 32 MB instead of 76–134 MB
  - Costs about 3× UI CPU while switching pages; negligible when idle
- [x] Debug aids
  - `AMLITE_DEBUG=1` logs the popup URL host/path
  - `AMLITE_POPUP_SHOT=<prefix>` saves popup screenshots
- [x] Tests: 59 Rust, 10/10 engine, clippy 0 warnings, mock sign-in tour passes
- [x] **Fixed Apple sign-in hanging after the e-mail step**
  - Root cause: QtWebEngine exposes WebAuthn, but three checks never settle:
    - `PublicKeyCredential.isConditionalMediationAvailable()`
    - `isUserVerifyingPlatformAuthenticatorAvailable()`
    - `getClientCapabilities()`
  - Apple's sign-in widget waits on these before setting up `usernamePasswordFlow`
  - After the e-mail step it then threw `Cannot read properties of undefined (reading 'trigger')`. The spinner never stopped and the page stayed half-built
  - Fix: `engine/engine.py` injects `NO_WEBAUTHN_JS` into every frame (a `QWebEngineScript` at DocumentCreation, main world, subframes included)
  - It hides `PublicKeyCredential` and makes `navigator.credentials.get/create` reject, so Apple falls back to the normal password flow
  - Verified through the DevTools protocol with a fake account and real key events:
    - federate 200 → signin/init 200 → password field shown → signin/complete 401 with Apple's normal "Check the account information" message
    - So the full SRP password path works. A real account goes on to 2FA, which only the user can complete
  - Debug aids (env-gated):
    - `AMLITE_POPUP_SCRIPT=<js file>` runs JS in the login popup
    - Popup console logs now include the level and the full source URL
    - `QTWEBENGINE_REMOTE_DEBUGGING` works for CDP inspection
  - Tests: engine 10/10; `--probe-media` still reports widevine:true, mseAac:true, aacPlayback ok
- [x] **Fixed the Apple Music sign-in not being saved**
  - Root cause: MusicKit keeps the session in localStorage (`music.<id>.media-user-token` etc.), and Chromium writes localStorage to disk lazily
  - The engine exited with `os._exit` right after teardown, and the app killed it after 0.5 s during the restart that follows sign-in, so nothing ever reached disk
  - Fix 1: engine teardown pumps the Qt event loop (400 ms after deleting the page, 400 ms after the profile) so storage commits. Verified: a localStorage value written in the engine page is on disk after a protocol quit
  - Fix 2: engine restarts are async in Rust (`engine.rs`)
    - The old engine is asked to quit and reaped on a blocking thread for up to 5 s (`EXIT_GRACE`) before the new engine opens the same profile
    - The UI does not freeze while this happens
    - App shutdown also waits up to 5 s
  - Fix 3 (backup): the page sends MusicKit's `music.*` localStorage entries to the engine after sign-in and on every `authorizationStatusDidChange`
    - The engine writes them to `~/.local/share/amlite/session.json` (mode 0600; deleted on sign-out)
    - They are restored into localStorage before `MusicKit.configure` on the next start
    - Restore path verified in a sandbox
  - Tests: engine 11/11 (new `test_session_file`), 59 Rust tests, clippy 0 warnings, mock sign-in tour and main tour pass
  - `--probe-media`: widevine true, mseAac true, AAC playback OK. One run timed out and two re-runs passed; it looks flaky under load

### Done (media controls and audio quality, merged into main)
- [x] **Playback confirmed on the user's real Apple Music account**: Pink Floyd "Time" played through amlite
- [x] Engine: Chromium's duplicate MPRIS player is disabled
  - The duplicate was `chromium.instanceN`, with length INT64_MAX
  - Flag: `--disable-features=HardwareMediaKeyHandling,MediaSessionService`
  - Verified in 3/3 runs (1 player with the flag, a duplicate without it); AAC playback still OK
- [x] MPRIS improvements
  - Ordered property queue
  - On track change: Metadata, then `Seeked(0)`, and Position resets to 0. `Seeked` also fires on jumps over 2 s
  - `xesam:asText` holds the full plain lyrics (left out when there are none)
  - Stopped/cleared when playback ends
  - Shuffle and LoopStatus work in both directions
  - Tests run on a private dbus-daemon
- [x] Live synced lyrics for the Dynamic Music Pill (`src/traylyric.rs`)
  - Pushes the current line with word timings via `org.gnome.Shell.TrayLyric` UpdateLyric (sender "amlite")
  - Clears on track change and stop; sends ♪ in instrumental gaps
- [x] Audio quality setting: `[playback] quality` = `high` (256 kbps AAC) or `standard` (64 kbps)
  - New engine command `setQuality`; `ready` reports the quality
  - MusicKit web has no Lossless or Atmos (verified from the musickit.js source)
- [x] Tests: 63 Rust, engine 12/12, clippy 0 warnings, UI tour OK

### Done (UI polish, merged from fix/ui)
- [x] Sidebar clicks fixed (root cause: `Adw.ActionRow` is not activatable by default, so clicks only selected the row)
- [x] Recently Added page
- [x] Every click gives visible feedback, and errors show toasts
- [x] Square 160 px cards with the text under the art, and a play button on hover
- [x] Blue accent theme with deeper, cool-tinted dark backgrounds (`data/style-dark.css`)
- [x] Pointer-click tours
  - `AMLITE_TOUR_CLICKS`: mock mode, 55/55
  - `AMLITE_TOUR_REAL`: real account, read-only, 56/56

### Done (packaging and docs)
- [x] `scripts/build-deb.sh` builds `dist/amlite_0.1.0_amd64.deb`
  - Dependencies from dpkg-shlibdeps, plus the PySide6 QtWebEngine packages
  - Contents: stripped binary, engine, desktop file, icon, docs
- [x] `scripts/install.sh` installs the newest .deb with `sudo apt install` (also `--rebuild`, `--uninstall`)
- [x] App icon (`data/icons/amlite.svg`)
- [x] Portable binary tarball (`scripts/build-tarball.sh`) and a podman clean-room build (`scripts/container-build.sh`)
- [x] Licensed under GPL-3.0-or-later
- [x] README rewritten
  - Covers features, installing via .deb/apt, a config table, and development/testing
- [x] ARCHITECTURE.md gained sections on session persistence, sign-in popup quirks, MPRIS/TrayLyric, packaging and testing
- [x] **Release v0.1.0** published on GitHub with the .deb
- [x] Tests on merged main
  - 63 Rust tests; engine 12/12 (one network-dependent real test is occasionally flaky); clippy 0 warnings
  - Screenshot tour 10/10, sign-in tour OK, click tour 55/55

### Done (0.1.1: layout, browse, crossfade)
- [x] Queue and lyrics are separate right-side panels (`Adw.OverlaySplitView`), toggled from the play bar; they overlay when the window is narrow
- [x] Play bar is a floating rounded island with smaller text; clicking the art/title opens the playing song's album (library or catalog)
- [x] Explore page: Apple Music charts (top songs/albums/playlists), overall or per genre
- [x] Apple Music Playlists page: Apple's editorial playlists, top and per genre
- [x] Library playlists listed in the sidebar ("Your Playlists"); Settings moved to the menu (Ctrl+,)
- [x] Crossfade: `[playback] crossfade` (0–12 s, default 6), engine command `setCrossfade`
  - Fade-out at the end of a song, fade-in after an automatic advance; applied to the media element so the user's volume is never changed
  - Not yet heard on real DRM audio
- [x] Engine: library songs get catalog album/artist ids (one `songs?ids=` lookup per queue change)
- [x] Tests: Rust all pass, engine 14/14 (+ real QtWebEngine stub test), clippy 0 warnings, click tour 55/55

### Done (0.1.2: library editing, artist pages, Now Playing)
- [x] Artist pages: top songs, latest release, albums, singles & EPs, similar artists; Play / Shuffle / Station
- [x] Song "⋯" menu: play next/later, start station, go to album/artist, add to library, add to playlist (or a new one), love / suggest less; album & playlist pages get Add to Library and ♥
- [x] Up Next: drag to reorder, remove, clear (engine `removeFromQueue` / `moveInQueue` / `clearQueue` via MusicKit's `queue.spliceQueueItems`)
- [x] Search: recent searches, suggestions, Top Results row
- [x] Keyboard shortcuts (menu → Keyboard Shortcuts)
- [x] Full-screen Now Playing (F11) with word-by-word lyrics; mini player (Ctrl+Shift+M)
- [x] Accent colour from the artwork (`[ui] artwork_accent`)
- [x] Radio page; For You in rows (Made for You, On Repeat, Recently Played, recommendations)
- [x] Sleep timer; resume the last queue paused at the saved position (`setQueue` `startTime` + `paused`)
- [x] Back navigation re-opens pages (routes) instead of re-showing a refilled widget
- [x] Not feasible: Sound Check (MusicKit has none). EQ via Web Audio probably works with Widevine but is untested on a real account, so it's not shipped
- [x] Not done: music videos (the engine is windowless, so they would be audio only)
- [ ] Unverified on a real account: library/playlist writes, ratings, stations, queue editing during real playback, resume
- [x] Tests: Rust 83, engine 24/24, clippy 0 warnings, click tour 58/58

### Memory
- **Total: about 230 MB** (UI 32 MB + engine 199 MB), with MusicKit loaded on a real token
- For comparison, Cider on the same machine: about 511 MB (233 MB resident + 278 MB swapped)
- UI process: 32 MB by default (low-memory cairo rendering); 76–134 MB with the GPU renderer
- Engine: about 199 MB PSS, single process (was about 289 MB before the 2026-12-10 optimisation pass). The sign-in popup adds about 95 MB, which is freed when the engine restarts after sign-in

### Unverified until a real Apple ID sign-in
- [x] Apple ID login popup renders Apple's sign-in form (idmsa.apple.com)
- [x] Login reaches the password step and Apple's password check (tested with a fake account)
- [ ] 2FA step with a real account
- [x] Full sign-in completed by the user
- [x] Session persists across the engine restart after sign-in (confirmed by the user)
- [x] Actual DRM audio playback (confirmed on the user's account)
- [ ] Item mapping on real data

### Done (0.1.3: full MPRIS, 2026-12-11)
- [x] TrackList (the queue: GoTo, RemoveTrack, AddTrack from song links), Playlists (library
  playlists, ActivatePlaylist, ActivePlaylist), OpenUri for music.apple.com links, Quit
- [x] Metadata: track/disc number, composer, release date, Loved, play count, last played,
  `amlite:explicit`, `amlite:audioTraits`; library songs link to their catalog URL
- [x] `xesam:asText` is word-timed LRC for synced lyrics, so Dynamic Music Pill uses Apple's lyrics
  for its own view too; the LRC parser now keeps a word's end at a closing `<mm:ss.xx>` tag
- [x] Checked live in mock mode on a private bus: playlist activated, queue listed, GoTo and Next

### Next
- [x] User completes a real Apple ID sign-in and plays a song (first real DRM playback test)
- [x] Packaging (.deb, install script, release)
- [ ] Real-world feedback from the user

## 2026-12-12

### Done (CLI, part of 0.1.4)
- [x] `amlite <command>` controls a running instance from a terminal (no sign-in command by design)
  - `src/cli.rs` (lib, pure): parser and status formatting, 20 unit tests
  - `src/ctl.rs` (bin): gio D-Bus client, no GTK init and no display needed
  - Transport and info go through MPRIS; "play recent-added/recent-played/playlist" goes through the app's `cli-play` GAction `(ssub)`, handled in `src/ui/remote.rs`
  - `--version`, `play`, `shuffle-recent [N]`, `pause`/`toggle`/`stop`/`next`/`prev`, `seek`, `volume`, `shuffle`, `repeat`, `status [--json]`, `queue`, `open`, `quit`
  - `play ...` auto-starts the app and retries until the engine is ready (up to 40 s)
  - Verified end to end in a private D-Bus session + headless mutter with the mock engine
  - Bugs the e2e run caught: double-boxed variants in `Properties.Set` and the action parameter; `println!` panicking on a closed pipe
  - `-b/--background` on `play`/`shuffle-recent`: app starts with the window hidden (`App::new(.., show)`, app held until quit). Verified with a Wayland protocol trace: 0 toplevels until `amlite open`

## 2026-12-16

- [x] Mixing: songs now overlap (second "tail deck" MusicKit instance). Study, measurements and
  limits in [docs/MIXING.md](docs/MIXING.md)
- [x] Mixing on full songs, signed in: the tail deck now seeks through MusicKit before lining up
  (it never lined up before), and the 45 ms correction applies to previews only. Checked from
  recordings of the speaker monitor, including one change with no seeking by hand
- [x] Mix autoplay: one unresolvable song id no longer rejects the whole `playLater` batch
- [x] 0.1.5: release also builds a Fedora .rpm and an Arch package (install-tested in clean
  containers; playback untested there)
- [x] 0.1.6: failed song downloads are retried (MusicKit's `loadSegmentError`) and logged;
  playback is stopped before the engine quits. Tested against a stub, not Apple's servers
- [x] 0.1.6: release also builds an AppImage
- [ ] Listen to mixing by ear, and on a Bluetooth output (timing measured on built-in speakers)
