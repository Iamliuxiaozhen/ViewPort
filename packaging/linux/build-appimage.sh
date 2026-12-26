#!/usr/bin/env bash
set -euo pipefail

VERSION="${1:-v0.1.0}"
ARCH="${ARCH:-x86_64}"
BIN_PATH="${BIN_PATH:-target/release/viewport-app}"
OUT_DIR="${OUT_DIR:-dist}"

if [[ ! -f "$BIN_PATH" ]]; then
  echo "error: release binary not found at '$BIN_PATH'" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"

# 1. Portable tar.gz archive
STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

TAR_ROOT="$STAGE_DIR/ViewPort-${VERSION}-linux-${ARCH}"
mkdir -p "$TAR_ROOT"
install -m 755 "$BIN_PATH" "$TAR_ROOT/viewport-app"
install -m 644 LICENSE "$TAR_ROOT/LICENSE"
install -m 644 THIRD_PARTY_LICENSES.md "$TAR_ROOT/THIRD_PARTY_LICENSES.md"
install -m 644 README.md "$TAR_ROOT/README.md"
install -m 644 packaging/linux/viewport.desktop "$TAR_ROOT/viewport.desktop"
install -m 644 packaging/linux/viewport.svg "$TAR_ROOT/viewport.svg"

tar -C "$STAGE_DIR" -czf "$OUT_DIR/ViewPort-${VERSION}-linux-${ARCH}.tar.gz" "ViewPort-${VERSION}-linux-${ARCH}"

# 2. AppImage (dynamically links host GStreamer LGPL libraries)
APPDIR="$STAGE_DIR/AppDir"
mkdir -p "$APPDIR/usr/bin" \
         "$APPDIR/usr/share/applications" \
         "$APPDIR/usr/share/icons/hicolor/scalable/apps" \
         "$APPDIR/usr/share/doc/viewport"

install -m 755 "$BIN_PATH" "$APPDIR/usr/bin/viewport-app"
install -m 644 packaging/linux/viewport.desktop "$APPDIR/viewport.desktop"
install -m 644 packaging/linux/viewport.desktop "$APPDIR/usr/share/applications/viewport.desktop"
install -m 644 packaging/linux/viewport.svg "$APPDIR/viewport.svg"
install -m 644 packaging/linux/viewport.svg "$APPDIR/usr/share/icons/hicolor/scalable/apps/viewport.svg"
install -m 644 LICENSE "$APPDIR/usr/share/doc/viewport/LICENSE"
install -m 644 THIRD_PARTY_LICENSES.md "$APPDIR/usr/share/doc/viewport/THIRD_PARTY_LICENSES.md"

cat > "$APPDIR/AppRun" <<'EOF'
#!/usr/bin/env bash
HERE="$(dirname "$(readlink -f "${0}")")"
exec "$HERE/usr/bin/viewport-app" "$@"
EOF
chmod 755 "$APPDIR/AppRun"

APPIMAGETOOL="${APPIMAGETOOL:-appimagetool}"
if command -v "$APPIMAGETOOL" >/dev/null 2>&1 || [[ -x "$APPIMAGETOOL" ]]; then
  APPIMAGE_EXTRACT_AND_RUN=1 ARCH="$ARCH" "$APPIMAGETOOL" \
    "$APPDIR" \
    "$OUT_DIR/ViewPort-${VERSION}-${ARCH}.AppImage"
else
  echo "warning: appimagetool not found; skipped AppImage generation" >&2
fi

# 3. Checksums
(
  cd "$OUT_DIR"
  sha256sum ViewPort-"${VERSION}"* > SHA256SUMS.txt
)

ls -lh "$OUT_DIR"
