#!/usr/bin/env bash
# Write dist/SHA256SUMS for the current version's packages (the .deb and tarball must be there;
# the .rpm, Arch package and AppImage are added if built). The apt server verifies the downloaded .deb
# against it before publishing.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"; cd "$ROOT/dist"
V=$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)
shopt -s nullglob
sha256sum "amlite_${V}_amd64.deb" "amlite-${V}-x86_64-linux.tar.gz" \
  "amlite-${V}"-*.x86_64.rpm "amlite-${V}"-*-x86_64.pkg.tar.zst \
  "amlite-${V}"-x86_64.AppImag[e] > SHA256SUMS
cat SHA256SUMS
