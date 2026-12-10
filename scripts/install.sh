#!/usr/bin/env bash
# Install amlite for the current user (~/.local). Re-run to update. Uninstall: scripts/install.sh --uninstall
set -euo pipefail
PREFIX=${PREFIX:-$HOME/.local}
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
if [ "${1:-}" = "--uninstall" ]; then
  rm -f "$PREFIX/bin/amlite" "$PREFIX/share/applications/amlite.desktop"
  rm -rf "$PREFIX/share/amlite/engine"
  echo "amlite removed (config in ~/.config/amlite and history in ~/.local/share/amlite kept)"
  exit 0
fi
cargo build --release --manifest-path "$ROOT/Cargo.toml"
install -Dm755 "$ROOT/target/release/amlite" "$PREFIX/bin/amlite"
install -Dm644 "$ROOT/engine/engine.py" "$PREFIX/share/amlite/engine/engine.py"
install -Dm644 "$ROOT/data/amlite.desktop" "$PREFIX/share/applications/amlite.desktop"
sed -i "s#^Exec=amlite#Exec=$PREFIX/bin/amlite#" "$PREFIX/share/applications/amlite.desktop"
update-desktop-database "$PREFIX/share/applications" 2>/dev/null || true
echo "Installed: $PREFIX/bin/amlite (engine in $PREFIX/share/amlite/engine)"
