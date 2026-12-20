#!/usr/bin/env bash
# Build dist/dotcue-<version>-x86_64.AppImage from target/release/dotcue.
# Usage: scripts/package-appimage.sh <version>
set -euo pipefail
cd "$(dirname "$0")/.."
version="${1:?usage: package-appimage.sh <version>}"
appimagetool_version=1.9.1

app=dist/AppDir
rm -rf "$app" && mkdir -p "$app/usr/bin" "$app/usr/share/applications" \
  "$app/usr/share/icons/hicolor/256x256/apps" "$app/usr/share/licenses/dotcue"
install -m 755 target/release/dotcue "$app/usr/bin/dotcue"
install -m 644 LICENSE "$app/usr/share/licenses/dotcue/LICENSE"
install -m 644 assets/icons/256.png "$app/usr/share/icons/hicolor/256x256/apps/dotcue.png"
cat > "$app/usr/share/applications/dotcue.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=DotCue
Comment=Control HTML and PowerPoint presentations from your phone
Comment[zh_TW]=用手機遙控 HTML 簡報和 PowerPoint 放映
Exec=dotcue %F
Icon=dotcue
Terminal=false
Categories=Office;Presentation;
DESKTOP
# appimagetool wants the .desktop file and the icon at the top of the AppDir too.
cp "$app/usr/share/applications/dotcue.desktop" "$app/"
cp assets/icons/256.png "$app/dotcue.png"
ln -sf usr/bin/dotcue "$app/AppRun"

tool=dist/tools/appimagetool-x86_64.AppImage
if [ ! -x "$tool" ]; then
  mkdir -p dist/tools
  curl -fsSL -o "$tool" \
    "https://github.com/AppImage/appimagetool/releases/download/${appimagetool_version}/appimagetool-x86_64.AppImage"
  chmod +x "$tool"
fi
# Extract-and-run: works without FUSE, as on CI machines and in containers.
APPIMAGE_EXTRACT_AND_RUN=1 ARCH=x86_64 "$tool" --no-appstream "$app" \
  "dist/dotcue-${version}-x86_64.AppImage"
echo "dist/dotcue-${version}-x86_64.AppImage"
