#!/usr/bin/env bash
# Wrap an openaxon binary in a macOS .app bundle.
#
#   scripts/bundle-macos.sh <path/to/openaxon> <output-dir>
#
# Launched from Finder the binary gets no arguments, so it opens the GUI.
set -euo pipefail

bin=${1:?usage: bundle-macos.sh <binary> <output-dir>}
out=${2:?usage: bundle-macos.sh <binary> <output-dir>}
here=$(cd "$(dirname "$0")/.." && pwd)
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$here/Cargo.toml" | head -1)

app="$out/OpenAxon.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$bin" "$app/Contents/MacOS/openaxon"

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>OpenAxon</string>
    <key>CFBundleDisplayName</key>
    <string>OpenAxon</string>
    <key>CFBundleIdentifier</key>
    <string>io.github.mostlyoperational18119.openaxon</string>
    <key>CFBundleExecutable</key>
    <string>openaxon</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSPrincipalClass</key>
    <string>NSApplication</string>
</dict>
</plist>
EOF

# Ad-hoc signature (required for Apple Silicon; not notarized).
codesign --force --sign - "$app"
echo "Built $app ($version)"
