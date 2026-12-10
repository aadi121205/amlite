# Progress

## 2026-12-10

### Done
- [x] Feasibility probe: QtWebEngine 6.10 offscreen. Widevine works, MSE AAC works
- [x] Architecture and engine protocol spec ([docs/ARCHITECTURE.md](docs/ARCHITECTURE.md))
- [x] Blueprint UI (main window layout, styling)
- [x] Rust engine client (spawns and talks to the hidden playback engine)
- [x] Integrations worker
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

### Unverified until a real developer token is available
- [ ] Actual DRM audio playback
- [ ] Apple ID login popup
- [ ] Item mapping on real data

### In progress
- [ ] Rust modules + tests: config, history, recommender, lyrics, lastfm, discord, mpris
- [ ] Autoplay wiring (Apple station mode + amlite Mix)

### Next
- [ ] First build, then a GUI test in mock mode (`cargo run -- --mock`)
- [ ] Test with a real Apple Music account
- [ ] Packaging
