# amlite

A lightweight, native Apple Music client for Linux, written in Rust with GTK4/libadwaita.
The UI is defined in Blueprint.

There's no Electron and no visible browser. The UI is fully native, and only a small,
windowless web engine handles Apple's DRM-protected audio.

> [!WARNING]
> **Beta release (0.1.6).** amlite is beta software: expect bugs, rough edges and
> changes between versions. Please [report issues](https://github.com/aadi121205/amlite/issues).

> **Status:** early but usable day to day. Sign-in, library, search, playback, lyrics,
> media keys, MPRIS and autoplay all work on a real account. See [PROGRESS.md](PROGRESS.md)
> for details and known gaps.

## Features

- **Sign in with Apple.** No Apple Developer account is needed. amlite opens Apple's own
  sign-in window (password and 2FA go only to Apple) and remembers the session.
- **Library:** songs, albums, playlists, recently played. Your playlists are listed in
  the sidebar. Add songs, albums and playlists to your library, add songs to playlists
  (or a new one), and Love / Suggest Less from any song's "⋯" menu.
- **For You:** Made for You mixes, On Repeat, Recently Played and Apple's
  recommendations, in rows.
- **Explore:** Apple Music charts (top songs, albums, playlists), overall or per genre.
- **Apple Music Playlists:** Apple's editorial playlists, overall and by genre.
- **Radio:** live radio, your station, and stations by genre. Start a station from any
  song or artist.
- **Search** across songs, albums, artists and playlists, with suggestions, Top Results
  and your recent searches.
- **Artist pages:** top songs, latest release, albums, singles & EPs, similar artists.
- **Now playing:** a floating play bar tinted with the artwork's colour; click the
  artwork or title to open the song's album. A full-screen Now Playing view with
  word-by-word lyrics, and a mini player.
- **Up Next** in its own side panel (toggle it from the play bar): drag to reorder,
  remove songs, clear; play next / play later, shuffle, repeat.
- **Mixing:** the end of a song overlaps the start of the next (0–12 s, default 6). Consecutive
  album tracks stay gapless. See [docs/MIXING.md](docs/MIXING.md).
- **Synced lyrics** in their own side panel, from Apple, with [LRCLIB](https://lrclib.net)
  as a fallback. The current line is highlighted, and clicking a line seeks to it.
- **Sleep timer** (15 min – 1 h, or the end of the current song) and **resume**: the last
  queue comes back, paused where you left it, when amlite starts.
- **Keyboard shortcuts:** Space, Ctrl+←/→, Shift+←/→, Ctrl+F/L/U, … (menu → Keyboard
  Shortcuts, or Ctrl+?).
- **Autoplay** when the queue runs out:
  - **Apple autoplay** continues with Apple's station for the current song.
  - **amlite Mix** is a local recommender. It scores candidates from similar artists,
    your listening history, genre overlap and skips, and avoids repeats and the same
    artist back to back. It's deterministic per seed and explained in `src/recommender.rs`.
- **Audio quality:** High (256 kbps AAC) or Data saver (64 kbps AAC). Apple's web
  player has no Lossless or Dolby Atmos.
- **System integration:**
  - MPRIS (`org.mpris.MediaPlayer2.amlite`) for media keys, GNOME's media controls and
    shell extensions. Track changes reset the position correctly. All four MPRIS
    interfaces are implemented: the play queue (`TrackList`: jump to, add or remove songs),
    your library playlists (`Playlists`), and `OpenUri` for `music.apple.com` links.
    Metadata includes track/disc number, composer, release date, Loved (`userRating`), play
    count, explicit/audio-quality flags (`amlite:explicit`, `amlite:audioTraits`), and the
    lyrics in `xesam:asText` (word-timed LRC when synced).
  - Live synced lyric lines, with word timing, are pushed to the
    [Dynamic Music Pill](https://extensions.gnome.org/) extension via its
    `org.gnome.Shell.TrayLyric` interface.
    If your GNOME accent colour changes with each song, that comes from the extension's
    "Sync GNOME Shell Accent Color" option, not from amlite. Turn it off with
    `gsettings --schemadir ~/.local/share/gnome-shell/extensions/dynamic-music-pill@andbal/schemas set org.gnome.shell.extensions.dynamic-music-pill sync-accent-color false`.
  - Discord Rich Presence (needs your own Discord application id).
  - Last.fm scrobbling ("now playing" and scrobbles).
- **Light on memory.** About 230 MB in total (UI ~32 MB, engine ~200 MB), measured
  idle with MusicKit loaded. For comparison, Cider measured about 511 MB on the same
  machine (resident plus swapped).

## Install (Debian/Ubuntu)

```sh
scripts/install.sh            # builds dist/amlite_<ver>_<arch>.deb if needed, then `sudo apt install` it
scripts/install.sh --rebuild  # rebuild the package first
scripts/install.sh --uninstall
```

`apt` pulls in the runtime dependencies (GTK4, libadwaita and the PySide6 QtWebEngine
modules). Prebuilt `.deb` files are attached to the
[GitHub releases](https://github.com/aadi121205/amlite/releases):

```sh
sudo apt install ./amlite_0.1.6_amd64.deb
```

### Install from the apt repository

```sh
sudo install -d -m 0755 /etc/apt/keyrings
sudo curl -fsSL https://repo.aadityabhatia.com/apt/amlite.gpg -o /etc/apt/keyrings/amlite.gpg
sudo tee /etc/apt/sources.list.d/amlite.sources >/dev/null <<'SRC'
Types: deb
URIs: https://repo.aadityabhatia.com/apt
Suites: stable
Components: main
Signed-By: /etc/apt/keyrings/amlite.gpg
SRC
sudo apt update && sudo apt install amlite     # later: sudo apt upgrade
```

The repository is signed (key `812D 2163 8D80 E985 BD04 3E99 5656 25AE 7750 2805`) and served over HTTPS;
how it is built and deployed is described in `deploy/apt/README.md`.

Every release ships a `SHA256SUMS` file. To check a manual download:
`sha256sum -c --ignore-missing SHA256SUMS`.

### Fedora and Arch Linux

Each release also has an `.rpm` (built on Fedora) and an Arch package. They are built and
install-tested in clean containers, but playback has only been tested on Ubuntu.

```sh
sudo dnf install ./amlite-0.1.6-1.fc*.x86_64.rpm         # Fedora
sudo pacman -U amlite-0.1.6-1-x86_64.pkg.tar.zst         # Arch
```

### AppImage

`amlite-<ver>-x86_64.AppImage` bundles GTK4, libadwaita, Python and QtWebEngine, so it
needs no packages installed. It needs glibc >= 2.41 (Debian 13, Ubuntu 25.04, Fedora 42 or
newer). It has only been tested on Ubuntu.

```sh
chmod +x amlite-0.1.6-x86_64.AppImage
./amlite-0.1.6-x86_64.AppImage
```

### Portable binary

Each release also has `amlite-<ver>-x86_64-linux.tar.gz`, a prebuilt binary plus the
engine. It needs GTK4 >= 4.18, libadwaita >= 1.7 and python3 with PySide6 QtWebEngine.

```sh
tar xzf amlite-0.1.6-x86_64-linux.tar.gz
amlite-0.1.6-x86_64-linux/install.sh          # installs to ~/.local (PREFIX=... to change)
amlite-0.1.6-x86_64-linux/install.sh --uninstall
```

**Widevine:** the engine needs the Widevine CDM for DRM playback. Installing Google
Chrome provides it, and amlite also finds Cider's copy. Otherwise set
`[engine].widevine_path`.

## Command line

amlite can be controlled from a terminal. The commands talk to the running app over D-Bus
(MPRIS plus one amlite action), so they are instant and need no window or display of their own.
There is no sign-in command: sign in once in the app.

```sh
amlite --version                 # amlite 0.1.6
amlite shuffle-recent            # shuffle your 10 most recently added songs
amlite shuffle-recent 25
amlite play recent-added -n 10 --shuffle
amlite play recent-played -n 5
amlite play playlist "Road Trip" --shuffle
amlite shuffle-recent -b         # -b: if amlite isn't running, start it with the window hidden
amlite play | pause | toggle | stop | next | prev
amlite seek 90 | +15 | -30       # absolute or relative, in seconds
amlite volume [0-100 | +N | -N]
amlite shuffle [on|off|toggle]   amlite repeat [off|one|all|toggle]
amlite status [--json]           # what is playing
amlite queue
amlite open | quit
```

`play ...` and `shuffle-recent` start amlite if it is not running; add `-b` / `--background` to keep the window hidden (it keeps playing until `amlite quit`; `amlite open` shows the window; `amlite --background` starts it hidden). `amlite --help` lists
everything, and `man amlite` has the full guide (installed by the `.deb` and the tarball's `install.sh`). Exit status: 0 ok, 1 amlite not reachable or the request failed, 2 bad usage.

## Build from source

Build dependencies:

```sh
sudo apt install cargo libgtk-4-dev libadwaita-1-dev blueprint-compiler libdbus-1-dev \
    python3-pyside6.qtwebenginecore python3-pyside6.qtwebenginewidgets python3-pyside6.qtwebchannel
```

```sh
cargo run --release           # normal mode
cargo run -- --mock           # try the UI with fake data, no Apple account needed
scripts/build-deb.sh          # build dist/amlite_<ver>_<arch>.deb
scripts/build-tarball.sh      # build dist/amlite-<ver>-<arch>-linux.tar.gz
scripts/container-build.sh    # build both in a clean Ubuntu 26.04 podman container and test-install
```

## How it works

```
┌──────────────────────────────┐  JSON lines over stdio  ┌───────────────────────────────┐
│ amlite (Rust, GTK4/adw)      │ ◀─────────────────────▶ │ engine.py (PySide6)           │
│  UI · library · queue        │                         │  windowless QtWebEngine       │
│  lyrics · MPRIS · TrayLyric  │                         │  MusicKit JS + Widevine CDM   │
│  Discord · Last.fm · Mix     │                         │  → audio out                  │
└──────────────────────────────┘                         └───────────────────────────────┘
```

The engine never shows a window except Apple's sign-in popup. amlite doesn't decrypt
anything itself: MusicKit JS plays the stream through the system Widevine CDM, as a
browser would. See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the design, the
engine protocol and module contracts.

## Configuration

Settings are in the app (menu → **Settings**, or Ctrl+,) and in `~/.config/amlite/config.toml`:

| Section | Key | Meaning |
|---|---|---|
| `[apple]` | `allow_web_token` | When no token is set, signing in uses the public token of the music.apple.com web player (default `true`) |
| | `developer_token` / `team_id` + `key_id` + `private_key_path` | Use your own MusicKit developer token, or sign one from your Apple Developer `.p8` key |
| `[playback]` | `autoplay` | `off` \| `apple` \| `mix` |
| | `quality` | `high` (256 kbps) \| `standard` (64 kbps) |
| | `crossfade` | Seconds over which songs are mixed into each other, `0` = off, max `12` (default `6`) |
| `[ui]` | `artwork_accent` | Tint amlite's own accent colour with the playing song's artwork (default `true`). Without it, amlite uses GNOME's accent. amlite only reads GNOME's accent and never changes it |
| | `low_memory` | Software (cairo) rendering: ~50–100 MB less RAM, slightly more CPU (default `true`) |
| `[discord]` | `enabled`, `client_id` | Rich presence |
| `[lastfm]` | `enabled`, `api_key`, `api_secret`, `username` | Scrobbling. The password is asked once in Settings and never stored |

Private data lives in `~/.local/share/amlite/`: the engine's browser profile, the
saved sign-in (`session.json`), the cached developer token, and play history. These
files are readable only by you. Never commit or share them.

## Development

- `cargo test`: unit and integration tests. MPRIS and TrayLyric tests run on a private
  `dbus-daemon`.
- `python3 -I engine/test_engine.py`: engine protocol tests (mock plus the real
  QtWebEngine).
- `scripts/headless-tour.sh <dir>`: runs the app in mock mode inside an isolated
  headless mutter and saves screenshots of every page. Add
  `AMLITE_TOUR_SIGNIN=1 AMLITE_MOCK_ARGS=--no-token` to test the sign-in flow.
- `python3 -I engine/engine.py --probe-media`: checks Widevine and AAC playback with
  the engine's exact settings.
- Debugging the engine: `AMLITE_DEBUG=1` (engine logs), and
  `QTWEBENGINE_REMOTE_DEBUGGING=127.0.0.1:9339` (Chrome DevTools protocol, including
  the sign-in popup).

## License

amlite is free software, released under the [GNU General Public License v3.0 or
later](LICENSE).
