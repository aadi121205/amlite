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

### Memory
- UI process: 76 MB PSS by default, 28 MB with low-memory rendering (measured headless)
- Engine with the page loaded: about 205 MB (python/Chromium 168 MB + 2 helper processes). An optimisation pass is in progress.

### Unverified until a real developer token is available
- [ ] Actual DRM audio playback
- [ ] Apple ID login popup
- [ ] Item mapping on real data

### Next
- [ ] Engine memory optimisation
- [ ] Real-account test (needs a developer token from the user)
- [ ] Packaging (.desktop / install script)
