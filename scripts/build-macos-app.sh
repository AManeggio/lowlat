#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --release -p lowlatd
app="${1:-$PWD/target/Lowlat.app}"
mkdir -p "$app/Contents/MacOS"
cp target/release/lowlatd "$app/Contents/MacOS/lowlatd"
xcrun swiftc -parse-as-library -target "$(uname -m)-apple-macosx13.0" macos/Lowlat.swift -o "$app/Contents/MacOS/Lowlat" -framework SwiftUI -framework AppKit -framework Security
cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>Lowlat</string>
<key>CFBundleIdentifier</key><string>com.lowlat.host</string>
<key>CFBundleName</key><string>Lowlat</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>0.1</string>
<key>LSMinimumSystemVersion</key><string>13.0</string>
<key>LSUIElement</key><true/>
</dict></plist>
PLIST
codesign --force --deep --sign - "$app"
echo "Built $app"
