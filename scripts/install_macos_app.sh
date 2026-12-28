#!/usr/bin/env bash
# Installs `dist/Rudmes.app` into `/Applications/Rudmes.app`, replacing any older
# copy cleanly so only one Rudmes instance exists on macOS.
#
# Usage:
#   ./scripts/install_macos_app.sh            # install existing dist/Rudmes.app
#   ./scripts/install_macos_app.sh --build    # rebuild release + package + install
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "${ROOT_DIR}"

DO_BUILD=false
VERSION="0.1.1"
for arg in "$@"; do
  case "${arg}" in
    --build) DO_BUILD=true ;;
    *) VERSION="${arg}" ;;
  esac
done

if [[ "${DO_BUILD}" == "true" || ! -d "dist/Rudmes.app" ]]; then
  echo "Building macOS release binary..."
  CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 cargo build --release
  ./scripts/package_macos_app.sh "${VERSION}"
fi

# Gracefully quit any running rudmes instances first so none overlap.
if pgrep -x rudmes >/dev/null 2>&1; then
  echo "Closing running Rudmes instance(s)..."
  osascript -e 'tell application id "dev.rudmes.desktop" to quit' >/dev/null 2>&1 || true
  for _ in 1 2 3 4 5; do
    pgrep -x rudmes >/dev/null 2>&1 || break
    sleep 0.3
  done
  pkill -x rudmes >/dev/null 2>&1 || true
fi

echo "Installing dist/Rudmes.app -> /Applications/Rudmes.app..."
rm -rf /Applications/Rudmes.app
ditto dist/Rudmes.app /Applications/Rudmes.app
xattr -dr com.apple.quarantine /Applications/Rudmes.app 2>/dev/null || true

echo "Launching /Applications/Rudmes.app..."
open /Applications/Rudmes.app
echo "Done! Installed $(du -sh /Applications/Rudmes.app | awk '{print $1}')."
