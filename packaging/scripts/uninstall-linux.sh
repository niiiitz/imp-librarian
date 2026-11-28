#!/usr/bin/env bash
set -euo pipefail

# ==============================================================================
# Imp Librarian (org.imp.librarian) — Clean Userland Uninstaller
# Preserves ~/.local/share/imp-librarian data unless --purge is passed.
# ==============================================================================

INSTALL_ROOT="${HOME}/.local/share/imp-librarian"
LOCAL_BIN="${HOME}/.local/bin/imp-librarian"
DESKTOP_FILE="${HOME}/.local/share/applications/org.imp.librarian.desktop"
ICON_FILE="${HOME}/.local/share/icons/hicolor/512x512/apps/org.imp.librarian.png"

pkill -f "imp-librarian/bin/librarian-server" >/dev/null 2>&1 || true
rm -f "${LOCAL_BIN}" "${DESKTOP_FILE}" "${ICON_FILE}"
rm -rf "${INSTALL_ROOT}/bin" "${INSTALL_ROOT}/ui"

if [[ "${1:-}" == "--purge" ]]; then
  rm -rf "${INSTALL_ROOT}"
fi

echo "✅ Uninstalled Imp Librarian userland launcher and desktop entry."
