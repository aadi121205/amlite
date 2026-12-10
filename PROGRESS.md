# Progress

## 2026-12-10

### Done
- [x] Feasibility probe: QtWebEngine 6.10 offscreen. Widevine works, MSE AAC works
- [x] Architecture and engine protocol spec ([docs/ARCHITECTURE.md](docs/ARCHITECTURE.md))
- [x] Blueprint UI (main window layout, styling)
- [x] Rust engine client (spawns and talks to the hidden playback engine)
- [x] Integrations worker

### In progress
- [ ] Python playback engine (`engine/engine.py`) + mock mode + tests
- [ ] Rust modules + tests: config, history, recommender, lyrics, lastfm, discord, mpris
- [ ] Autoplay wiring (Apple station mode + amlite Mix)

### Next
- [ ] Build and GUI test in mock mode (`cargo run -- --mock`)
- [ ] Test with a real Apple Music account
- [ ] Packaging
