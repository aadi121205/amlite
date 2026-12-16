#!/usr/bin/env bash
# Lay out a built amlite under DESTDIR/usr, as a distro package ships it (used by build-rpm.sh
# and build-arch.sh).  Usage: scripts/stage.sh <destdir>   (after `cargo build --release`)
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
D="${1:?destdir}/usr"
cd "$ROOT"
install -Dm755 target/release/amlite   "$D/bin/amlite"
strip --strip-unneeded "$D/bin/amlite"
install -Dm644 engine/engine.py        "$D/share/amlite/engine/engine.py"
install -Dm644 data/amlite.desktop     "$D/share/applications/amlite.desktop"
install -Dm644 data/icons/amlite.svg   "$D/share/icons/hicolor/scalable/apps/amlite.svg"
install -Dm644 data/amlite.1           "$D/share/man/man1/amlite.1"
gzip -9n "$D/share/man/man1/amlite.1"
install -Dm644 README.md docs/ARCHITECTURE.md -t "$D/share/doc/amlite/"
install -Dm644 LICENSE                 "$D/share/licenses/amlite/LICENSE"
