#!/usr/bin/env bash
# Install hicolor launcher assets into the given package prefix.
set -eu
cd "$(dirname "$0")"
id=io.github.ejb1123.MixWire
theme="${1:?expected an absolute install prefix}/share/icons/hicolor"
install -Dm644 "$id.svg" "$theme/scalable/apps/$id.svg"
for png in icons/*.png; do
    size=$(basename "$png" .png)
    install -Dm644 "$png" "$theme/${size}x${size}/apps/$id.png"
done
