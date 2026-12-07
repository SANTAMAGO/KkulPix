#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="0.1.0"
ARCH="$(uname -m)"
DIST_DIR="$ROOT_DIR/dist"
APP_NAME="HoneyView.app"
APP_DIR="$DIST_DIR/$APP_NAME"
DMG_NAME="HoneyView-${VERSION}-${ARCH}.dmg"
DMG_PATH="$DIST_DIR/$DMG_NAME"
STAGING_DIR="$DIST_DIR/.dmg-staging"

"$ROOT_DIR/bundle/build-app.sh"

echo "==> Preparing DMG staging directory..."
rm -rf "$STAGING_DIR" "$DMG_PATH"
mkdir -p "$STAGING_DIR"

cp -R "$APP_DIR" "$STAGING_DIR/$APP_NAME"
ln -s /Applications "$STAGING_DIR/Applications"

echo "==> Creating compressed macOS installer DMG: $DMG_PATH"
hdiutil create \
    -volname "HoneyView ${VERSION}" \
    -srcfolder "$STAGING_DIR" \
    -ov \
    -format UDZO \
    -imagekey zlib-level=9 \
    "$DMG_PATH"

rm -rf "$STAGING_DIR"

echo ""
echo "=========================================="
echo " Installer ready!"
echo "   App : $APP_DIR"
echo "   DMG : $DMG_PATH"
echo "=========================================="
