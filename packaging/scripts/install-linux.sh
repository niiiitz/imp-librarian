#!/usr/bin/env bash
set -euo pipefail

# ==============================================================================
# Imp Librarian (org.imp.librarian) — 100% Userland Installer for Bazzite/SteamOS
# ==============================================================================

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
INSTALL_ROOT="${HOME}/.local/share/imp-librarian"
BIN_DEST="${INSTALL_ROOT}/bin"
UI_DEST="${INSTALL_ROOT}/ui"
LOCAL_BIN="${HOME}/.local/bin"
APPLICATIONS_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/512x512/apps"

echo "Installing Imp Librarian (org.imp.librarian) into userland (${INSTALL_ROOT})..."

if [[ ! -f "${SCRIPT_DIR}/bin/librarian-server" ]]; then
  echo "ERROR: librarian-server binary not found in ${SCRIPT_DIR}/bin/" >&2
  exit 1
fi

mkdir -p "${BIN_DEST}" "${UI_DEST}" "${LOCAL_BIN}" "${APPLICATIONS_DIR}" "${ICON_DIR}"

cp -f "${SCRIPT_DIR}/bin/librarian-server" "${BIN_DEST}/librarian-server"
cp -f "${SCRIPT_DIR}/bin/imp-librarian-launch" "${BIN_DEST}/imp-librarian-launch"
chmod +x "${BIN_DEST}/librarian-server" "${BIN_DEST}/imp-librarian-launch"

rm -rf "${UI_DEST:?}/"*
cp -R "${SCRIPT_DIR}/ui/"* "${UI_DEST}/"

cp -f "${SCRIPT_DIR}/icons/org.imp.librarian.png" "${ICON_DIR}/org.imp.librarian.png"
ln -sf "${BIN_DEST}/imp-librarian-launch" "${LOCAL_BIN}/imp-librarian"

sed \
  -e "s|__LIBRARIAN_BIN__|${BIN_DEST}/imp-librarian-launch|g" \
  -e "s|__LIBRARIAN_ICON__|org.imp.librarian|g" \
  "${SCRIPT_DIR}/desktop/org.imp.librarian.desktop" > "${APPLICATIONS_DIR}/org.imp.librarian.desktop"
chmod 0644 "${APPLICATIONS_DIR}/org.imp.librarian.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "${APPLICATIONS_DIR}" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t "${HOME}/.local/share/icons/hicolor" >/dev/null 2>&1 || true
fi

echo "✅ Installed Imp Librarian:"
echo "   • Command: ${LOCAL_BIN}/imp-librarian"
echo "   • Desktop: ${APPLICATIONS_DIR}/org.imp.librarian.desktop"
