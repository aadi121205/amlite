#!/usr/bin/env bash
# Install amlite from the compiled .deb with apt (apt pulls in GTK4, libadwaita and
# the PySide6/QtWebEngine engine dependencies).
#   scripts/install.sh              install dist/amlite_*.deb (builds it if missing)
#   scripts/install.sh --rebuild    rebuild the package first
#   scripts/install.sh --uninstall  remove amlite (your config/sign-in in ~ are kept)
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
case "${1:-}" in
  --uninstall) sudo apt remove -y amlite; echo "amlite removed (~/.config/amlite and ~/.local/share/amlite kept)"; exit 0;;
  --rebuild) "$ROOT/scripts/build-deb.sh";;
esac
DEB=$(ls -t "$ROOT"/dist/amlite_*_"$(dpkg --print-architecture)".deb 2>/dev/null | head -1 || true)
if [ -z "$DEB" ]; then "$ROOT/scripts/build-deb.sh"; DEB=$(ls -t "$ROOT"/dist/amlite_*.deb | head -1); fi
echo "Installing $DEB"
sudo apt install -y "$DEB"
if ! ls /opt/google/chrome/WidevineCdm/_platform_specific/*/libwidevinecdm.so >/dev/null 2>&1 \
   && ! ls ~/.config/sh.cider.genten/WidevineCdm/*/_platform_specific/*/libwidevinecdm.so >/dev/null 2>&1; then
  echo "Note: no Widevine CDM found. Install Google Chrome (or set [engine].widevine_path) for playback."
fi
echo "Done: run 'amlite' or open it from the app grid."
