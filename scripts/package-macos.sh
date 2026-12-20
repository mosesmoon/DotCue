#!/usr/bin/env bash
# Build dist/dotcue-<version>-macos-universal.dmg: one app for Apple silicon and Intel.
# Runs on macOS (needs lipo, iconutil, codesign, hdiutil).
# Usage: scripts/package-macos.sh <version>
set -euo pipefail
cd "$(dirname "$0")/.."
version="${1:?usage: package-macos.sh <version>}"
plist_version="${version#v}"
case "$plist_version" in [0-9]*) ;; *) plist_version=0.0.0 ;; esac

for target in aarch64-apple-darwin x86_64-apple-darwin; do
  cargo build --release --locked --target "$target"
done

app=dist/DotCue.app
rm -rf dist/DotCue.app dist/dmg dist/dotcue.iconset
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
lipo -create -output "$app/Contents/MacOS/dotcue" \
  target/aarch64-apple-darwin/release/dotcue \
  target/x86_64-apple-darwin/release/dotcue

# Icon: macOS wants each size at 1x and 2x.
set_dir=dist/dotcue.iconset
mkdir -p "$set_dir"
for s in 16 32 128 256 512; do
  cp "assets/icons/$s.png" "$set_dir/icon_${s}x${s}.png"
  cp "assets/icons/$((s * 2)).png" "$set_dir/icon_${s}x${s}@2x.png"
done
iconutil -c icns "$set_dir" -o "$app/Contents/Resources/dotcue.icns"

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>DotCue</string>
  <key>CFBundleDisplayName</key><string>DotCue</string>
  <key>CFBundleIdentifier</key><string>io.github.mosesmoon.dotcue</string>
  <key>CFBundleExecutable</key><string>dotcue</string>
  <key>CFBundleIconFile</key><string>dotcue</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>NSLocalNetworkUsageDescription</key><string>讓同一個 Wi‑Fi 的手機連到 DotCue 遙控簡報。</string>
  <key>CFBundleShortVersionString</key><string>${plist_version}</string>
  <key>CFBundleVersion</key><string>${plist_version}</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.productivity</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

# Ad-hoc signature: not notarized, but Apple silicon refuses to run unsigned code at all.
codesign --force --deep --sign - "$app"

mkdir -p dist/dmg
cp -R "$app" dist/dmg/
cp LICENSE dist/dmg/LICENSE
ln -s /Applications dist/dmg/Applications
dmg="dist/dotcue-${version}-macos-universal.dmg"
rm -f "$dmg"
hdiutil create -volname dotcue -srcfolder dist/dmg -ov -format UDZO "$dmg"
echo "$dmg"
