#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
UNIVERSAL=0
VERSION="0.1.0"
BUILD_NUMBER="1"
SIGN_IDENTITY=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --universal)
      UNIVERSAL=1
      shift
      ;;
    --version)
      VERSION="${2:?missing value for --version}"
      shift 2
      ;;
    --build-number)
      BUILD_NUMBER="${2:?missing value for --build-number}"
      shift 2
      ;;
    --sign-identity)
      SIGN_IDENTITY="${2:?missing value for --sign-identity}"
      shift 2
      ;;
    -h|--help)
      cat <<EOF
Usage: $(basename "$0") [OPTIONS]

Options:
  --universal            Build universal arm64 + x86_64 binaries
  --version <VER>        CFBundleShortVersionString (default: 0.1.0)
  --build-number <N>     CFBundleVersion (default: 1)
  --sign-identity <ID>   Code signing identity (auto-detects Developer ID Application, else ad-hoc '-')
EOF
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

export MACOSX_DEPLOYMENT_TARGET="14.0"

RESOURCES_DIR="$ROOT/Sources/QuarterPassed/Resources"
ICNS_PATH="$RESOURCES_DIR/AppIcon.icns"
INFO_PLIST_SRC="$RESOURCES_DIR/Info.plist"
ENTITLEMENTS="$ROOT/Sources/QuarterPassed/Entitlements/Direct.entitlements"

if [[ ! -f "$ICNS_PATH" || "$ROOT/scripts/generate-icon.swift" -nt "$ICNS_PATH" || "$ROOT/assets/logo.svg" -nt "$ICNS_PATH" ]]; then
  echo "Generating AppIcon.icns..."
  swift "$ROOT/scripts/generate-icon.swift" "$RESOURCES_DIR"
fi

if [[ "$UNIVERSAL" -eq 1 ]]; then
  "$ROOT/scripts/build-rust-macos.sh" --universal
  echo "Building universal qp-cli (aarch64 + x86_64)..."
  cargo build --manifest-path "$ROOT/Cargo.toml" -p qp-cli --release --target aarch64-apple-darwin
  cargo build --manifest-path "$ROOT/Cargo.toml" -p qp-cli --release --target x86_64-apple-darwin
  mkdir -p "$ROOT/build/bin"
  QP_BIN="$ROOT/build/bin/qp"
  lipo -create \
    "$ROOT/target/aarch64-apple-darwin/release/qp" \
    "$ROOT/target/x86_64-apple-darwin/release/qp" \
    -output "$QP_BIN"

  echo "Building universal QuarterPassed Swift binary..."
  swift build --package-path "$ROOT" -c release --arch arm64 --arch x86_64
  SWIFT_BIN="$ROOT/.build/apple/Products/Release/QuarterPassed"
else
  "$ROOT/scripts/build-rust-macos.sh" --host-only
  echo "Building host qp-cli..."
  cargo build --manifest-path "$ROOT/Cargo.toml" -p qp-cli --release
  QP_BIN="$ROOT/target/release/qp"

  echo "Building host QuarterPassed Swift binary..."
  swift build --package-path "$ROOT" -c release
  SWIFT_BIN="$(swift build --package-path "$ROOT" -c release --show-bin-path)/QuarterPassed"
fi

if [[ ! -x "$QP_BIN" ]]; then
  echo "Missing built qp binary at $QP_BIN" >&2
  exit 1
fi
if [[ ! -x "$SWIFT_BIN" ]]; then
  echo "Missing built QuarterPassed binary at $SWIFT_BIN" >&2
  exit 1
fi

APP_DIR="$ROOT/build/QuarterPassed.app"
CONTENTS_DIR="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
APP_RESOURCES_DIR="$CONTENTS_DIR/Resources"

rm -rf "$APP_DIR"
mkdir -p "$MACOS_DIR" "$APP_RESOURCES_DIR"

cp "$SWIFT_BIN" "$MACOS_DIR/QuarterPassed"
cp "$QP_BIN" "$MACOS_DIR/qp"
chmod +x "$MACOS_DIR/QuarterPassed" "$MACOS_DIR/qp"

cp "$ICNS_PATH" "$APP_RESOURCES_DIR/AppIcon.icns"
cp "$INFO_PLIST_SRC" "$CONTENTS_DIR/Info.plist"

/usr/libexec/PlistBuddy -c "Set :CFBundleShortVersionString $VERSION" "$CONTENTS_DIR/Info.plist"
/usr/libexec/PlistBuddy -c "Set :CFBundleVersion $BUILD_NUMBER" "$CONTENTS_DIR/Info.plist"

if [[ -z "$SIGN_IDENTITY" ]]; then
  DETECTED_ID="$(security find-identity -v -p codesigning 2>/dev/null | awk -F'"' '/Developer ID Application:/ { print $2; exit }' || true)"
  if [[ -n "$DETECTED_ID" ]]; then
    SIGN_IDENTITY="$DETECTED_ID"
  else
    SIGN_IDENTITY="-"
  fi
fi

echo "Signing QuarterPassed.app with identity: $SIGN_IDENTITY"
if [[ "$SIGN_IDENTITY" == "-" ]]; then
  codesign --force --sign - "$MACOS_DIR/qp"
  codesign --force --sign - --entitlements "$ENTITLEMENTS" "$APP_DIR"
else
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" "$MACOS_DIR/qp"
  codesign --force --options runtime --timestamp --sign "$SIGN_IDENTITY" --entitlements "$ENTITLEMENTS" "$APP_DIR"
fi

codesign --verify --deep --strict --verbose=2 "$APP_DIR"
echo "Built and verified $APP_DIR"
