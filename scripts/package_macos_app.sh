#!/usr/bin/env bash
# Builds and packages `dist/Rudmes.app` for macOS Apple Silicon (`P7-08`).
set -euo pipefail

APP_NAME="Rudmes"
VERSION="${1:-0.1.3}"
VERSION="${VERSION#v}"
BUNDLE_DIR="dist/${APP_NAME}.app"
CONTENTS="${BUNDLE_DIR}/Contents"
MACOS_DIR="${CONTENTS}/MacOS"
BIN_PATH="target/release/rudmes"

if [[ ! -f "${BIN_PATH}" ]]; then
  echo "Building release binary..."
  cargo build --release
fi

rm -rf "${BUNDLE_DIR}"
mkdir -p "${MACOS_DIR}" "${CONTENTS}/Resources"
cp "${BIN_PATH}" "${MACOS_DIR}/rudmes"
chmod +x "${MACOS_DIR}/rudmes"

if [[ -f "assets/AppIcon.icns" ]]; then
  cp "assets/AppIcon.icns" "${CONTENTS}/Resources/AppIcon.icns"
fi

cat > "${CONTENTS}/Info.plist" << EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>rudmes</string>
  <key>CFBundleDisplayName</key><string>rudmes</string>
  <key>CFBundleIdentifier</key><string>dev.rudmes.desktop</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleExecutable</key><string>rudmes</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>Database / SQL File</string>
      <key>CFBundleTypeRole</key><string>Editor</string>
      <key>CFBundleTypeExtensions</key>
      <array>
        <string>sql</string>
        <string>sqlite</string>
        <string>sqlite3</string>
        <string>db</string>
        <string>duckdb</string>
        <string>csv</string>
        <string>tsv</string>
        <string>json</string>
        <string>jsonl</string>
      </array>
    </dict>
  </array>
</dict>
</plist>
EOF

if command -v codesign >/dev/null 2>&1; then
  SIGN_ID="${RUDMES_CODESIGN_IDENTITY:--}"
  codesign --force --sign "${SIGN_ID}" --options runtime "${BUNDLE_DIR}" || true
fi

echo "Packaged ${BUNDLE_DIR} ($(du -sh "${BUNDLE_DIR}" | awk '{print $1}'))"
