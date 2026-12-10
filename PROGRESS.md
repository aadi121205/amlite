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

### Memory
- UI process: 76 MB PSS by default, 28 MB with low-memory rendering (measured headless)
- Engine: about 195 MB PSS, single process (was about 289 MB)

### Unverified until a real Apple ID sign-in
- [ ] Actual DRM audio playback
- [x] Apple ID login popup loads (idmsa.apple.com). A full sign-in hasn't been done yet
- [ ] Item mapping on real data

### Next
- [ ] User completes a real Apple ID sign-in and plays a song (first real DRM playback test)
- [ ] Packaging (.desktop / install script)
