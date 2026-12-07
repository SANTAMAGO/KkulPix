#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_NAME="KkulPix.app"
BUILD_DIR="$ROOT_DIR/target/release"
DIST_DIR="$ROOT_DIR/dist"
APP_DIR="$DIST_DIR/$APP_NAME"

echo "==> Building KkulPix (release)..."
cargo build --release --offline --manifest-path "$ROOT_DIR/Cargo.toml"

echo "==> Packaging $APP_DIR..."
mkdir -p "$DIST_DIR"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

cp "$BUILD_DIR/kkulpix" "$APP_DIR/Contents/MacOS/kkulpix"
chmod +x "$APP_DIR/Contents/MacOS/kkulpix"
cp "$ROOT_DIR/bundle/Info.plist" "$APP_DIR/Contents/Info.plist"
printf 'APPL????' > "$APP_DIR/Contents/PkgInfo"

if [ -f "$ROOT_DIR/bundle/AppIcon.icns" ]; then
    cp "$ROOT_DIR/bundle/AppIcon.icns" "$APP_DIR/Contents/Resources/AppIcon.icns"
fi

echo "==> Ad-hoc code signing $APP_NAME..."
codesign --force --deep --sign - "$APP_DIR"

echo "==> Verifying signature..."
codesign --verify --deep --strict "$APP_DIR"

echo "Done! App bundle ready at: $APP_DIR"
