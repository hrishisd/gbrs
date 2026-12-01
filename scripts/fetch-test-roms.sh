#!/usr/bin/env bash
# Download the public test ROMs used by tests/rom_suite.rs.
#
# Pinned to c-sp/game-boy-test-roms v7.0, which bundles prebuilt Blargg, mooneye,
# dmg-acid2, Mealybug Tearoom, gbmicrotest and SameSuite ROMs plus reference screenshots.
# The zip is checked against a fixed SHA-256, so the ROM set cannot change silently.
#
# Usage: scripts/fetch-test-roms.sh [dest]   (default: target/test-roms, which the suite reads)
set -euo pipefail
VER=v7.0
SHA256="b9a9d7a1075aa35a3d07c07c34974048672d8520dca9e07a50178f5860c3832c"
URL="https://github.com/c-sp/game-boy-test-roms/releases/download/$VER/game-boy-test-roms-$VER.zip"

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
DEST="${1:-$REPO_ROOT/target/test-roms}"
ZIP="$DEST/game-boy-test-roms-$VER.zip"
mkdir -p "$DEST"

if [ -d "$DEST/$VER" ] && [ -f "$DEST/$VER/.complete" ]; then
  echo "Test ROMs already present: $DEST/$VER"
  exit 0
fi

if [ ! -f "$ZIP" ]; then
  echo "Downloading $URL"
  curl -sSfL --retry 5 --retry-delay 5 --retry-all-errors -o "$ZIP.part" "$URL"
  mv "$ZIP.part" "$ZIP"
fi

if command -v sha256sum >/dev/null; then
  actual="$(sha256sum "$ZIP" | cut -d' ' -f1)"
else
  actual="$(shasum -a 256 "$ZIP" | cut -d' ' -f1)"
fi
if [ "$actual" != "$SHA256" ]; then
  echo "SHA-256 mismatch for $ZIP: expected $SHA256, got $actual" >&2
  rm -f "$ZIP"
  exit 1
fi

rm -rf "$DEST/$VER"
mkdir "$DEST/$VER"
unzip -q "$ZIP" -d "$DEST/$VER"
touch "$DEST/$VER/.complete"
echo "Test ROMs ready: $DEST/$VER"
