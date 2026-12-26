#!/usr/bin/env bash
# Regenerate embedded and desktop assets with librsvg.
set -eu
cd "$(dirname "$0")"
mkdir -p icons
for size in 16 22 24 32 48 64 128 256; do
    rsvg-convert -w "$size" -h "$size" io.github.ejb1123.MixWire.svg -o "icons/$size.png"
done
