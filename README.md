# amlite

A lightweight, native Apple Music client for Linux, written in Rust with
GTK4 / libadwaita and a Blueprint-defined UI.

> **Status: work in progress.** Not yet usable for day-to-day listening.
> See [PROGRESS.md](PROGRESS.md) for what's done and what's next.

## Why it's light

- **Native UI.** Every window, list and control is GTK4/libadwaita, driven by Rust.
  No Electron and no visible browser.
- **Playback only in a hidden engine.** Apple Music streams are DRM-protected, so
  amlite starts a small, windowless PySide6 QtWebEngine process. It runs
  MusicKit JS and decrypts with the system Widevine CDM. It has no UI of its own
  and talks to the Rust app over a simple line-based protocol.
- The web engine does decryption and audio only. Browsing, the library,
  lyrics, integrations and the queue are native.

## Architecture

```
┌────────────────────────────┐   stdio JSON protocol   ┌─────────────────────────────┐
│ amlite (Rust, GTK4/adw)    │ ◀─────────────────────▶ │ engine.py (PySide6,         │
│  UI · library · queue ·    │                         │  offscreen QtWebEngine)     │
│  lyrics · MPRIS · Discord  │                         │  MusicKit JS + Widevine     │
│  Last.fm · recommender     │                         │  → audio out                │
└────────────────────────────┘                         └─────────────────────────────┘
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full design and the
engine protocol spec.

## Features (planned / in progress)

- Search the Apple Music catalog
- Library: songs, albums, artists, playlists
- Playlists and a play queue
- Time-synced lyrics, with [LRCLIB](https://lrclib.net) as a fallback
- MPRIS media controls, including the current lyric line
- Discord Rich Presence
- Last.fm scrobbling
- Autoplay:
  - **Apple station mode**: continue with Apple's station for the current track
  - **amlite Mix**: a local recommender built from your listening history

## Requirements

Debian/Ubuntu packages:

```sh
sudo apt install libgtk-4-dev libadwaita-1-dev blueprint-compiler libdbus-1-dev \
    python3-pyside6.qtwebenginecore python3-pyside6.qtwebenginewidgets
```

Also needed:

- A Rust toolchain (stable, via rustup)
- **Widevine CDM.** Installing Google Chrome provides `libwidevinecdm.so`, which
  the engine loads for DRM playback.
- An Apple Music subscription for real playback.

## Build & run

```sh
cargo run --release          # normal mode
cargo run -- --mock          # try the UI without an Apple account (mock engine + data)
```

## Developer token

Apple Music's web API needs a MusicKit **developer token**. amlite does not ship
one. You can either:

- paste an existing MusicKit developer token, or
- let amlite sign one from your own Apple Developer `.p8` key (Team ID + Key ID).

Set this up in **Settings**, or edit `~/.config/amlite/config.toml` yourself.
Keep your `.p8` key and tokens private. Never commit them.

## License

TBD.
