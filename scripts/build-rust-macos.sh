#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
MODE="host-only" # host-only | universal

while [[ $# -gt 0 ]]; do
  case "$1" in
    --universal) MODE="universal"; shift ;;
    --host-only) MODE="host-only"; shift ;;
    *) echo "Unknown arg: $1" >&2; exit 2 ;;
  esac
done

export MACOSX_DEPLOYMENT_TARGET="14.0"

XCFRAMEWORK_DIR="$ROOT/build/QpFFI.xcframework"
HEADER_SRC="$ROOT/crates/qp-ffi/include/qp_ffi.h"
MODULEMAP_SRC="$ROOT/crates/qp-ffi/include/module.modulemap"

rm -rf "$XCFRAMEWORK_DIR"

if [[ "$MODE" == "universal" ]]; then
  echo "Building qp-ffi for aarch64-apple-darwin + x86_64-apple-darwin..."
  cargo build --manifest-path "$ROOT/Cargo.toml" -p qp-ffi --release --target aarch64-apple-darwin
  cargo build --manifest-path "$ROOT/Cargo.toml" -p qp-ffi --release --target x86_64-apple-darwin

  SLICE_ID="macos-arm64_x86_64"
  SLICE_DIR="$XCFRAMEWORK_DIR/$SLICE_ID"
  mkdir -p "$SLICE_DIR/Headers"

  lipo -create \
    "$ROOT/target/aarch64-apple-darwin/release/libqp_ffi.a" \
    "$ROOT/target/x86_64-apple-darwin/release/libqp_ffi.a" \
    -output "$SLICE_DIR/libqp_ffi.a"
  ARCHS_PLIST='			<array>
				<string>arm64</string>
				<string>x86_64</string>
			</array>'
else
  HOST_ARCH="$(uname -m)"
  if [[ "$HOST_ARCH" == "arm64" ]]; then
    RUST_TARGET="aarch64-apple-darwin"
    SLICE_ID="macos-arm64"
    SWIFT_ARCH="arm64"
  else
    RUST_TARGET="x86_64-apple-darwin"
    SLICE_ID="macos-x86_64"
    SWIFT_ARCH="x86_64"
  fi
  echo "Building qp-ffi for $RUST_TARGET..."
  cargo build --manifest-path "$ROOT/Cargo.toml" -p qp-ffi --release --target "$RUST_TARGET"

  SLICE_DIR="$XCFRAMEWORK_DIR/$SLICE_ID"
  mkdir -p "$SLICE_DIR/Headers"
  cp "$ROOT/target/$RUST_TARGET/release/libqp_ffi.a" "$SLICE_DIR/libqp_ffi.a"
  ARCHS_PLIST="			<array>
				<string>${SWIFT_ARCH}</string>
			</array>"
fi

cp "$HEADER_SRC" "$SLICE_DIR/Headers/qp_ffi.h"
cp "$MODULEMAP_SRC" "$SLICE_DIR/Headers/module.modulemap"

cat > "$XCFRAMEWORK_DIR/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>AvailableLibraries</key>
	<array>
		<dict>
			<key>HeadersPath</key>
			<string>Headers</string>
			<key>LibraryIdentifier</key>
			<string>${SLICE_ID}</string>
			<key>LibraryPath</key>
			<string>libqp_ffi.a</string>
			<key>SupportedArchitectures</key>
${ARCHS_PLIST}
			<key>SupportedPlatform</key>
			<string>macos</string>
		</dict>
	</array>
	<key>CFBundlePackageType</key>
	<string>XFWK</string>
	<key>XCFrameworkFormatVersion</key>
	<string>1.0</string>
</dict>
</plist>
EOF

echo "Built $XCFRAMEWORK_DIR ($SLICE_ID)"
