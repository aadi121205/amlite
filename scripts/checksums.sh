#!/usr/bin/env bash
# Write dist/SHA256SUMS for the current version's .deb and tarball. The apt server verifies
# the downloaded .deb against it before publishing.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"; cd "$ROOT/dist"
V=$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)
sha256sum "amlite_${V}_amd64.deb" "amlite-${V}-x86_64-linux.tar.gz" > SHA256SUMS
cat SHA256SUMS
