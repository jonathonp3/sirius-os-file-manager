#!/bin/bash
set -euo pipefail

APP=vela
APP_ID=org.siriusos.Vela
ROOT=$(cd "$(dirname "$0")/.." && pwd)
TARGET=${CARGO_TARGET_DIR:-$ROOT/target}
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)

APPDIR=$(mktemp -d)
chmod 755 "$APPDIR"
trap 'rm -rf "$APPDIR"' EXIT

mkdir -p "$APPDIR/usr/bin" "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/scalable/apps" \
  "$APPDIR/usr/share/icons/hicolor/256x256/apps" \
  "$APPDIR/usr/share/metainfo"

install -m755 "$TARGET/release/$APP" "$APPDIR/usr/bin/$APP"
install -m644 "$ROOT/packaging/$APP_ID.desktop" "$APPDIR/usr/share/applications/$APP_ID.desktop"
install -m644 "$ROOT/packaging/$APP_ID.svg" "$APPDIR/usr/share/icons/hicolor/scalable/apps/$APP_ID.svg"
install -m644 "$ROOT/packaging/$APP_ID.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/$APP_ID.png"
install -m644 "$ROOT/packaging/$APP_ID.metainfo.xml" "$APPDIR/usr/share/metainfo/$APP_ID.metainfo.xml"
printf 'X-AppImage-Version=%s\n' "$VERSION" >> "$APPDIR/usr/share/applications/$APP_ID.desktop"

cp "$APPDIR/usr/share/applications/$APP_ID.desktop" "$APPDIR/$APP_ID.desktop"
cp "$APPDIR/usr/share/icons/hicolor/scalable/apps/$APP_ID.svg" "$APPDIR/$APP_ID.svg"
cp "$APPDIR/usr/share/icons/hicolor/256x256/apps/$APP_ID.png" "$APPDIR/$APP_ID.png"
cp "$APPDIR/usr/share/icons/hicolor/256x256/apps/$APP_ID.png" "$APPDIR/.DirIcon"

cat > "$APPDIR/AppRun" <<'RUN'
#!/bin/sh
HERE=$(dirname "$(readlink -f "$0")")
export XDG_DATA_DIRS="$HERE/usr/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
exec "$HERE/usr/bin/vela" "$@"
RUN
chmod +x "$APPDIR/AppRun"
chmod -R a+rX "$APPDIR"

TOOL="${APPIMAGETOOL:-$TARGET/appimagetool-x86_64.AppImage}"
if [ ! -x "$TOOL" ]; then
  curl -fsSL --retry 3 -o "$TOOL" https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage
  chmod +x "$TOOL"
fi
TOOL=$(readlink -f "$TOOL")

mkdir -p "$ROOT/dist"
(
  cd "$ROOT/dist"
  ARCH=x86_64 APPIMAGE_EXTRACT_AND_RUN=1 "$TOOL" -n \
    -u "gh-releases-zsync|jonathonp3|sirius-os-file-manager|latest|Vela-*.AppImage.zsync" \
    "$APPDIR" "Vela-$VERSION.AppImage"
)

IMAGE="$ROOT/dist/Vela-$VERSION.AppImage"
if command -v zsyncmake >/dev/null 2>&1; then
  zsyncmake -u "gh-releases-zsync|jonathonp3|sirius-os-file-manager|latest|Vela-*.AppImage.zsync" \
    -o "$IMAGE.zsync" "$IMAGE"
fi
