#!/usr/bin/env bash
# Render the app icon from its SVG sources into assets/icons/*.png and assets/icon.ico.
# Needs rsvg-convert (librsvg) and ImageMagick. Run it again after changing an SVG.
set -euo pipefail
cd "$(dirname "$0")/.."
out=assets/icons
mkdir -p "$out"
# 16-32 px use the simplified drawing; larger sizes the full one.
for s in 16 24 32; do
  rsvg-convert -w "$s" -h "$s" assets/icon-small.svg -o "$out/$s.png"
done
for s in 48 64 128 256 512 1024; do
  rsvg-convert -w "$s" -h "$s" assets/icon.svg -o "$out/$s.png"
done
cp "$out/512.png" assets/icon.png
# One .ico holding every size Windows asks for.
convert "$out"/{16,24,32,48,64,128,256}.png assets/icon.ico
echo "rendered $(ls "$out" | wc -l) PNGs, assets/icon.png and assets/icon.ico"
