#!/usr/bin/env bash
set -euo pipefail

# ==============================================================================
# Imp Librarian (org.imp.librarian) — Standalone Portable Windows Release Packager
# Produces:
#   dist/imp-librarian-windows-portable/Imp Librarian.exe
#   dist/imp-librarian-windows-portable-x86_64.zip
# ==============================================================================

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "${REPO_ROOT}"

export PATH="/usr/local/opt/node@24/bin:/opt/homebrew/opt/node@24/bin:/opt/homebrew/bin:/usr/local/bin:${HOME}/.cargo/bin:${PATH}"
CARGO_BIN="${CARGO_BIN:-$(command -v cargo || echo "${HOME}/.cargo/bin/cargo")}"
RUST_TARGET="x86_64-pc-windows-gnu"
OUT_DIR="${REPO_ROOT}/dist/imp-librarian-windows-portable"
ZIP_ARCHIVE="${REPO_ROOT}/dist/imp-librarian-windows-portable-x86_64.zip"

echo "============================================================"
echo " Building Imp Librarian Portable Windows Package (${RUST_TARGET})"
echo "============================================================"

echo "1/3 Building production React UI (ui/dist)..."
if [[ "${IMP_SKIP_UI_BUILD:-0}" == "1" && -f "${REPO_ROOT}/ui/dist/index.html" ]]; then
  echo "   • Using prebuilt ui/dist"
else
  npm --prefix ui run build
fi

echo "2/3 Cross-compiling release Windows binary (${RUST_TARGET})..."
if [[ -z "${IMP_EMBEDDED_ACOUSTID_API_KEY:-}" ]]; then
  for CAND_ENV in "${REPO_ROOT}/.env" "${REPO_ROOT}/../simp/.env" "${REPO_ROOT}/../imp/.env" "${HOME}/simp/.env"; do
    if [[ -f "${CAND_ENV}" ]]; then
      EMBED_ACOUSTID="$(ENV_FILE="${CAND_ENV}" python3 -c '
import os
for line in open(os.environ["ENV_FILE"], encoding="utf-8"):
    line = line.strip()
    if line and not line.startswith("#") and "=" in line:
        k, v = line.split("=", 1)
        if k.strip() in ("ACOUSTID_API_KEY", "IMP_ACOUSTID_API_KEY"):
            print(v.strip().strip("\x27\x22"), end="")
            break
' 2>/dev/null || true)"
      if [[ -n "${EMBED_ACOUSTID}" ]]; then
        export IMP_EMBEDDED_ACOUSTID_API_KEY="${EMBED_ACOUSTID}"
        echo "   • Baked AcoustID Application key into release binary"
        break
      fi
    fi
  done
fi
if [[ -x "/usr/local/bin/x86_64-w64-mingw32-gcc" && -x "/usr/local/bin/x86_64-w64-mingw32-ar" ]]; then
  TOOLCHAIN_BIN="/usr/local/bin"
elif [[ -x "${HOME}/.cache/simp-toolchain/bin/x86_64-w64-mingw32-gcc" && -x "${HOME}/.cache/simp-toolchain/bin/x86_64-w64-mingw32-ar" ]]; then
  TOOLCHAIN_BIN="${HOME}/.cache/simp-toolchain/bin"
  mkdir -p /tmp/imp-librarian-zig-cache
  export ZIG_GLOBAL_CACHE_DIR=/tmp/imp-librarian-zig-cache
  export ZIG_LOCAL_CACHE_DIR=/tmp/imp-librarian-zig-cache
elif command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
  TOOLCHAIN_BIN="$(dirname "$(command -v x86_64-w64-mingw32-gcc)")"
else
  echo "ERROR: x86_64-w64-mingw32-gcc not found (install mingw-w64 or place wrappers in ~/.cache/simp-toolchain/bin)." >&2
  exit 1
fi

export PATH="${TOOLCHAIN_BIN}:${PATH}"
export CC_x86_64_pc_windows_gnu="${TOOLCHAIN_BIN}/x86_64-w64-mingw32-gcc"
export CXX_x86_64_pc_windows_gnu="${TOOLCHAIN_BIN}/x86_64-w64-mingw32-g++"
export AR_x86_64_pc_windows_gnu="${TOOLCHAIN_BIN}/x86_64-w64-mingw32-ar"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="${TOOLCHAIN_BIN}/x86_64-w64-mingw32-gcc"

"${CARGO_BIN}" build --release --manifest-path "${REPO_ROOT}/src-tauri/Cargo.toml" --bin imp-librarian --target "${RUST_TARGET}" --locked
BUILT_EXE="${REPO_ROOT}/target/${RUST_TARGET}/release/imp-librarian.exe"
if [[ ! -f "${BUILT_EXE}" ]]; then
  echo "ERROR: Expected built binary at ${BUILT_EXE}" >&2
  exit 1
fi

echo "3/3 Staging dist/imp-librarian-windows-portable/ and creating ZIP archive..."
rm -rf "${OUT_DIR}" "${ZIP_ARCHIVE}"
mkdir -p "${OUT_DIR}/data/bin"

cp "${BUILT_EXE}" "${OUT_DIR}/Imp Librarian.exe"

WEBVIEW2_DLL_PATH="$(find "${REPO_ROOT}/target/${RUST_TARGET}/release/build" -path "*/webview2-com-sys-*/out/x64/WebView2Loader.dll" 2>/dev/null | head -n 1 || true)"
if [[ -n "${WEBVIEW2_DLL_PATH}" && -f "${WEBVIEW2_DLL_PATH}" ]]; then
  cp "${WEBVIEW2_DLL_PATH}" "${OUT_DIR}/WebView2Loader.dll"
  echo "   • Staged WebView2Loader.dll beside Imp Librarian.exe"
else
  echo "   ⚠ WebView2Loader.dll not found under target/${RUST_TARGET}/release/build; Windows 10/11 still runs if Edge WebView2 is installed."
fi

# Optional Authenticode code signing (matches Imp's package-windows.sh hooks)
WINDOWS_TIMESTAMP_URL="${WINDOWS_TIMESTAMP_URL:-http://timestamp.digicert.com}"
WIN_SIGN_CMD="${IMP_WINDOWS_SIGN_CMD:-}"
if [[ -n "${WIN_SIGN_CMD}" ]]; then
  echo "   • Signing Imp Librarian.exe via custom sign command..."
  ${WIN_SIGN_CMD} "${OUT_DIR}/Imp Librarian.exe"
elif [[ -n "${WINDOWS_PFX_PATH:-}" && -f "${WINDOWS_PFX_PATH}" ]]; then
  if command -v osslsigncode >/dev/null 2>&1; then
    echo "   • Signing Imp Librarian.exe with Authenticode certificate (${WINDOWS_PFX_PATH})..."
    mv "${OUT_DIR}/Imp Librarian.exe" "${OUT_DIR}/imp-librarian-unsigned.exe"
    osslsigncode sign \
      -pkcs12 "${WINDOWS_PFX_PATH}" \
      -pass "${WINDOWS_PFX_PASSWORD:-}" \
      -n "Imp Librarian" \
      -i "https://github.com/niiiitz/imp-librarian" \
      -h sha256 \
      -t "${WINDOWS_TIMESTAMP_URL}" \
      -in "${OUT_DIR}/imp-librarian-unsigned.exe" \
      -out "${OUT_DIR}/Imp Librarian.exe"
    rm -f "${OUT_DIR}/imp-librarian-unsigned.exe"
    echo "   ✓ Authenticode signature embedded into Imp Librarian.exe"
  elif command -v signtool.exe >/dev/null 2>&1; then
    echo "   • Signing Imp Librarian.exe with signtool.exe (${WINDOWS_PFX_PATH})..."
    signtool.exe sign /f "${WINDOWS_PFX_PATH}" /p "${WINDOWS_PFX_PASSWORD:-}" /fd SHA256 /tr "${WINDOWS_TIMESTAMP_URL}" /td SHA256 "${OUT_DIR}/Imp Librarian.exe"
    echo "   ✓ Authenticode signature embedded into Imp Librarian.exe"
  else
    echo "   ⚠ WINDOWS_PFX_PATH is set, but neither osslsigncode nor signtool.exe was found in PATH"
  fi
fi

cat > "${OUT_DIR}/portable.txt" <<'EOF'
Imp Librarian Portable Mode Marker
==================================
Keeping this file (portable.txt) next to Imp Librarian.exe stores librarian.db,
undo journals, and saved API keys in the sibling data\ folder.

Delete portable.txt if you prefer Imp Librarian to store data in
%LOCALAPPDATA%\imp-librarian instead.
EOF

cat > "${OUT_DIR}/README-WINDOWS.txt" <<'EOF'
======================================================================
 Imp Librarian — Windows Portable Edition (x86_64)
======================================================================

1. HOW TO LAUNCH
   Double-click `Imp Librarian.exe`.
   - Uses Microsoft Edge WebView2 (preinstalled on Windows 10/11).
   - Automatically connects to a local running Imp instance at
     http://127.0.0.1:18888 (set IMP_DAEMON_URL to override if needed).

2. PORTABLE MODE (`data\` FOLDER)
   - Because `portable.txt` sits next to `Imp Librarian.exe`, your SQLite
     catalog cache (`data\librarian.db`), undo journals, and saved API keys
     (`data\api_keys.json` or optional `data\.env`) live inside `data\`.
   - Delete `portable.txt` to use `%LOCALAPPDATA%\imp-librarian` instead.

3. OPTIONAL FFMPEG FALLBACK FOR ACOUSTID
   - If you run AcoustID fingerprinting on malformed MP3/audio files where
     built-in pure-Rust decoding fails, place `ffmpeg.exe` in `data\bin\`
     or add `ffmpeg.exe` to your Windows PATH.
EOF

(cd "${REPO_ROOT}/dist" && python3 -m zipfile -c "${ZIP_ARCHIVE}" imp-librarian-windows-portable)

echo "============================================================"
echo "✅ Windows Portable Release Ready:"
echo "   • Directory:   ${OUT_DIR}"
echo "   • ZIP Archive: ${ZIP_ARCHIVE}"
echo "============================================================"
