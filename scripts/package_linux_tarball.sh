#!/usr/bin/env bash
# Packages a Linux tarball with the release binary, Freedesktop .desktop entry,
# multi-size hicolor PNG icons, and a one-line user installer.
set -euo pipefail

VERSION="${1:-0.1.1}"
VERSION="${VERSION#v}"
BIN_PATH="target/release/rudmes"
STAGE="dist/rudmes-v${VERSION}-x86_64-unknown-linux-gnu"
OUT="dist/rudmes-v${VERSION}-x86_64-unknown-linux-gnu.tar.gz"

if [[ ! -f "${BIN_PATH}" ]]; then
  echo "Building release binary..."
  cargo build --release
fi

rm -rf "${STAGE}" "${OUT}"
mkdir -p "${STAGE}/bin" "${STAGE}/share/applications" "${STAGE}/share/icons/hicolor/512x512/apps" "${STAGE}/share/icons/hicolor/256x256/apps" "${STAGE}/share/icons/hicolor/128x128/apps" "${STAGE}/share/icons/hicolor/64x64/apps" "${STAGE}/share/icons/hicolor/32x32/apps"
cp "${BIN_PATH}" "${STAGE}/bin/rudmes"
chmod +x "${STAGE}/bin/rudmes"
cp assets/rudmes.desktop "${STAGE}/share/applications/rudmes.desktop"
cp assets/rudmes-icon.png "${STAGE}/share/icons/hicolor/512x512/apps/rudmes.png"

if command -v python3 >/dev/null 2>&1 && python3 -c "import PIL" >/dev/null 2>&1; then
  python3 - "${STAGE}" <<'PY'
import sys
from pathlib import Path
from PIL import Image
stage = Path(sys.argv[1])
im = Image.open("assets/rudmes-icon.png").convert("RGBA")
for sz in (512, 256, 128, 64, 32):
    im.resize((sz, sz), Image.Resampling.LANCZOS).save(
        stage / f"share/icons/hicolor/{sz}x{sz}/apps/rudmes.png", "PNG"
    )
PY
else
  for sz in 256 128 64 32; do
    cp assets/rudmes-icon.png "${STAGE}/share/icons/hicolor/${sz}x${sz}/apps/rudmes.png"
  done
fi

cat > "${STAGE}/install.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="${HOME}/.local"
mkdir -p "${PREFIX}/bin" "${PREFIX}/share/applications"
install -m 755 "${SCRIPT_DIR}/bin/rudmes" "${PREFIX}/bin/rudmes"
install -m 644 "${SCRIPT_DIR}/share/applications/rudmes.desktop" "${PREFIX}/share/applications/rudmes.desktop"
cp -R "${SCRIPT_DIR}/share/icons" "${PREFIX}/share/"
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "${PREFIX}/share/applications" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -f -t "${PREFIX}/share/icons/hicolor" || true
fi
echo "Installed rudmes to ${PREFIX}/bin/rudmes with desktop launcher and icon."
EOF
chmod +x "${STAGE}/install.sh"

tar -C dist -czf "${OUT}" "$(basename "${STAGE}")"
rm -rf "${STAGE}"
echo "Packaged ${OUT} ($(du -sh "${OUT}" | awk '{print $1}'))"
