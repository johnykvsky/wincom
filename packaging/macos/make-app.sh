#!/bin/sh
# Builds a macOS .app bundle: make-app.sh <binary> <output.app>
set -eu

BIN=${1:?usage: make-app.sh <binary> <output.app>}
APP=${2:?usage: make-app.sh <binary> <output.app>}
DIR=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$DIR/crates/app/Cargo.toml" | head -n 1)

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/wincom"
sed "s/@VERSION@/$VERSION/g" "$DIR/packaging/macos/Info.plist" > "$APP/Contents/Info.plist"

# Icon: render the SVG to PNG and build an .icns when the macOS/Homebrew tools are available.
if [ -f "$DIR/data/wincom.svg" ]; then
  TMP=$(mktemp -d)
  if command -v rsvg-convert >/dev/null 2>&1; then
    rsvg-convert -w 1024 -h 1024 "$DIR/data/wincom.svg" -o "$TMP/icon.png" 2>/dev/null || true
  elif command -v qlmanage >/dev/null 2>&1; then
    qlmanage -t -s 1024 -o "$TMP" "$DIR/data/wincom.svg" >/dev/null 2>&1 || true
    [ -f "$TMP/wincom.svg.png" ] && mv "$TMP/wincom.svg.png" "$TMP/icon.png"
  fi
  if [ -f "$TMP/icon.png" ] && command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
    mkdir -p "$TMP/wincom.iconset"
    for s in 16 32 128 256 512; do
      sips -z "$s" "$s" "$TMP/icon.png" --out "$TMP/wincom.iconset/icon_${s}x${s}.png" >/dev/null 2>&1 || true
      d=$((s * 2))
      sips -z "$d" "$d" "$TMP/icon.png" --out "$TMP/wincom.iconset/icon_${s}x${s}@2x.png" >/dev/null 2>&1 || true
    done
    iconutil -c icns "$TMP/wincom.iconset" -o "$APP/Contents/Resources/wincom.icns" >/dev/null 2>&1 || true
  fi
  rm -rf "$TMP"
fi

# Ad-hoc signature so the locally built bundle runs without Gatekeeper complaining.
codesign --force --deep --sign - "$APP" >/dev/null 2>&1 || true

echo "built $APP"
