#!/usr/bin/env bash
set -euo pipefail

# ==============================================================================
# Imp Librarian (org.imp.librarian) — Userland Linux / Bazzite / SteamOS Bundle
# Produces:
#   dist/imp-librarian-linux-userland/
#   dist/imp-librarian-linux-userland-x86_64.tar.gz
# ==============================================================================

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "${REPO_ROOT}"

export PATH="/usr/local/opt/node@24/bin:/opt/homebrew/opt/node@24/bin:/opt/homebrew/bin:/usr/local/bin:${HOME}/.cargo/bin:${PATH}"
CARGO_BIN="${CARGO_BIN:-$(command -v cargo || echo "${HOME}/.cargo/bin/cargo")}"
HOST_OS="$(uname -s)"
HOST_ARCH="$(uname -m)"
ARCH="${IMP_TARGET_ARCH:-x86_64}"
OUT_DIR="${REPO_ROOT}/dist/imp-librarian-linux-userland"
ARCHIVE="${REPO_ROOT}/dist/imp-librarian-linux-userland-${ARCH}.tar.gz"

echo "============================================================"
echo " Building Imp Librarian Userland Linux Package (${ARCH})"
echo "============================================================"

echo "1/3 Building production React UI (ui/dist)..."
if [[ "${IMP_SKIP_UI_BUILD:-0}" == "1" && -f "${REPO_ROOT}/ui/dist/index.html" ]]; then
  echo "   • Using prebuilt ui/dist"
else
  npm --prefix ui run build
fi

echo "2/3 Building release librarian-server binary (${ARCH})..."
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
if [[ "${HOST_OS}" != "Linux" || "${ARCH}" != "${HOST_ARCH}" ]]; then
  RUST_TARGET="${ARCH}-unknown-linux-gnu"
  TOOLCHAIN_BIN="${HOME}/.cache/simp-toolchain/bin"
  GCC_WRAPPER="${TOOLCHAIN_BIN}/${ARCH}-linux-gnu-gcc"
  AR_WRAPPER="${TOOLCHAIN_BIN}/${ARCH}-linux-gnu-ar"
  if [[ ! -x "${GCC_WRAPPER}" || ! -x "${AR_WRAPPER}" ]]; then
    echo "ERROR: Expected cross-compiler wrappers at ${GCC_WRAPPER} and ${AR_WRAPPER}." >&2
    exit 1
  fi
  mkdir -p /tmp/imp-librarian-zig-cache
  export ZIG_GLOBAL_CACHE_DIR=/tmp/imp-librarian-zig-cache
  export ZIG_LOCAL_CACHE_DIR=/tmp/imp-librarian-zig-cache
  export PATH="${TOOLCHAIN_BIN}:${PATH}"
  TARGET_UPPER="$(printf '%s' "${RUST_TARGET}" | tr '[:lower:]-' '[:upper:]_')"
  TARGET_LOWER="$(printf '%s' "${RUST_TARGET}" | tr '[:upper:]-' '[:lower:]_')"
  export "CC_${TARGET_LOWER}=${GCC_WRAPPER}"
  export "CXX_${TARGET_LOWER}=${GCC_WRAPPER}"
  export "AR_${TARGET_LOWER}=${AR_WRAPPER}"
  export "CARGO_TARGET_${TARGET_UPPER}_LINKER=${GCC_WRAPPER}"

  "${CARGO_BIN}" build --release -p librarian-server --target "${RUST_TARGET}" --locked
  BUILT_BIN="${REPO_ROOT}/target/${RUST_TARGET}/release/librarian-server"
else
  "${CARGO_BIN}" build --release -p librarian-server --locked
  BUILT_BIN="${REPO_ROOT}/target/release/librarian-server"
fi

echo "3/3 Assembling dist/imp-librarian-linux-userland/ and tarball..."
rm -rf "${OUT_DIR}" "${ARCHIVE}"
mkdir -p \
  "${OUT_DIR}/bin" \
  "${OUT_DIR}/ui" \
  "${OUT_DIR}/icons" \
  "${OUT_DIR}/desktop"

cp "${BUILT_BIN}" "${OUT_DIR}/bin/librarian-server"
chmod +x "${OUT_DIR}/bin/librarian-server"
cp -R "${REPO_ROOT}/ui/dist/"* "${OUT_DIR}/ui/"
cp "${REPO_ROOT}/src-tauri/icons/icon.png" "${OUT_DIR}/icons/org.imp.librarian.png"
cp "${REPO_ROOT}/packaging/desktop/org.imp.librarian.desktop" "${OUT_DIR}/desktop/org.imp.librarian.desktop"
cp "${REPO_ROOT}/packaging/scripts/install-linux.sh" "${OUT_DIR}/install-linux.sh"
cp "${REPO_ROOT}/packaging/scripts/uninstall-linux.sh" "${OUT_DIR}/uninstall-linux.sh"

cat > "${OUT_DIR}/bin/imp-librarian-launch" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail

INSTALL_ROOT="${HOME}/.local/share/imp-librarian"
SERVER_BIN="${INSTALL_ROOT}/bin/librarian-server"
UI_DIR="${INSTALL_ROOT}/ui"
PORT="18899"
URL="http://127.0.0.1:${PORT}"

if [[ ! -x "${SERVER_BIN}" ]]; then
  SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  SERVER_BIN="${SCRIPT_DIR}/librarian-server"
  UI_DIR="${SCRIPT_DIR}/../ui"
fi

if ! curl -fsS --max-time 1 "${URL}/api/status" >/dev/null 2>&1; then
  export IMP_LIBRARIAN_UI_DIR="${UI_DIR}"
  nohup "${SERVER_BIN}" >/tmp/imp-librarian.log 2>&1 &
  for _ in $(seq 1 30); do
    if curl -fsS --max-time 1 "${URL}/api/status" >/dev/null 2>&1; then
      break
    fi
    sleep 0.2
  done
fi

for BROWSER in google-chrome chromium chromium-browser microsoft-edge brave-browser; do
  if command -v "${BROWSER}" >/dev/null 2>&1; then
    exec "${BROWSER}" --app="${URL}" --class=org.imp.librarian >/dev/null 2>&1 &
    exit 0
  fi
done

if command -v flatpak >/dev/null 2>&1; then
  for FP_ID in org.chromium.Chromium com.google.Chrome com.brave.Browser com.microsoft.Edge; do
    if flatpak info "${FP_ID}" >/dev/null 2>&1; then
      exec flatpak run "${FP_ID}" --app="${URL}" --class=org.imp.librarian >/dev/null 2>&1 &
      exit 0
    fi
  done
fi

exec xdg-open "${URL}" >/dev/null 2>&1 &
EOF

chmod +x "${OUT_DIR}/bin/imp-librarian-launch" "${OUT_DIR}/install-linux.sh" "${OUT_DIR}/uninstall-linux.sh"

if [[ "${HOST_OS}" == "Darwin" ]]; then
  xattr -cr "${OUT_DIR}" 2>/dev/null || true
  COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -C "${REPO_ROOT}/dist" -czf "${ARCHIVE}" "imp-librarian-linux-userland"
else
  tar --no-xattrs -C "${REPO_ROOT}/dist" -czf "${ARCHIVE}" "imp-librarian-linux-userland"
fi

echo "============================================================"
echo "✅ Userland Linux Bundle Ready (${ARCH}):"
echo "   • Directory: ${OUT_DIR}"
echo "   • Tarball:   ${ARCHIVE}"
echo "============================================================"
