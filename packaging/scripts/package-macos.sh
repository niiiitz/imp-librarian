#!/usr/bin/env bash
set -euo pipefail

# ==============================================================================
# Imp Librarian (org.imp.librarian) — Native macOS .app Bundle & Signed Release
# Produces:
#   dist/Imp Librarian.app
#   dist/Imp-Librarian-macos-arm64.zip
# ==============================================================================

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "${REPO_ROOT}"

export PATH="/usr/local/opt/node@24/bin:/opt/homebrew/opt/node@24/bin:${HOME}/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin:${PATH:-}"

PYTHON_BIN="/usr/bin/python3"
if [[ ! -x "${PYTHON_BIN}" ]]; then
  PYTHON_BIN="$(command -v python3)"
fi

HOST_ARCH="$(uname -m)"
if [[ "${HOST_ARCH}" == "arm64" || "${HOST_ARCH}" == "aarch64" ]]; then
  ARCH_SLUG="arm64"
else
  ARCH_SLUG="${HOST_ARCH}"
fi

APP_BUNDLE="${REPO_ROOT}/dist/Imp Librarian.app"
ZIP_ARCHIVE="${REPO_ROOT}/dist/Imp-Librarian-macos-${ARCH_SLUG}.zip"
ENTITLEMENTS="${REPO_ROOT}/packaging/macos/entitlements.plist"

echo "============================================================"
echo " Building Imp Librarian macOS .app (${ARCH_SLUG})"
echo "============================================================"

# 0. Optional release version synchronization
TARGET_VERSION="${1:-${IMP_LIBRARIAN_VERSION:-}}"
if [[ -n "${TARGET_VERSION}" ]]; then
  SYNCED_VERSION="$(TARGET_VERSION="${TARGET_VERSION}" "${PYTHON_BIN}" - <<'PY'
import json, os, re

raw_ver = os.environ["TARGET_VERSION"].strip().lstrip("v")

for p_path in ["package.json", "ui/package.json", "src-tauri/tauri.conf.json"]:
    if os.path.isfile(p_path):
        with open(p_path, "r", encoding="utf-8") as f:
            data = json.load(f)
        if data.get("version") != raw_ver:
            data["version"] = raw_ver
            with open(p_path, "w", encoding="utf-8") as f:
                json.dump(data, f, indent=2)
                f.write("\n")

if os.path.isfile("Cargo.toml"):
    with open("Cargo.toml", "r", encoding="utf-8") as f:
        src = f.read()
    next_src = re.sub(
        r'(\[workspace\.package\]\s*\nversion\s*=\s*)"[^"]+"',
        rf'\1"{raw_ver}"',
        src,
        count=1,
    )
    if next_src != src:
        with open("Cargo.toml", "w", encoding="utf-8") as f:
            f.write(next_src)

if os.path.isfile("Cargo.lock"):
    with open("Cargo.lock", "r", encoding="utf-8") as f:
        lock_src = f.read()
    lock_next = re.sub(
        r'(name = "(?:imp-librarian|librarian-core|librarian-server)"\nversion = )"[^"]+"',
        rf'\1"{raw_ver}"',
        lock_src,
    )
    if lock_next != lock_src:
        with open("Cargo.lock", "w", encoding="utf-8") as f:
            f.write(lock_next)

if os.path.isfile("README.md"):
    with open("README.md", "r", encoding="utf-8") as f:
        readme_src = f.read()
    shield_ver = raw_ver.replace("-", "--")
    readme_next = re.sub(
        r"\[!\[Status: v[^\]]+\]\(https://img\.shields\.io/badge/status-v[^)]+\)\]\([^)]+\)",
        f"[![Status: v{raw_ver}](https://img.shields.io/badge/status-v{shield_ver}-ff6a00?style=flat-square)](https://github.com/niiiitz/imp-librarian/releases)",
        readme_src,
    )
    readme_next = re.sub(
        r"## Download Imp Librarian \(\x60v[^\x60]+\x60\)",
        f"## Download Imp Librarian (\x60v{raw_ver}\x60)",
        readme_next,
    )
    readme_next = re.sub(
        r"(https://github\.com/niiiitz/imp-librarian/releases/download/)v[^/]+/",
        rf"\1v{raw_ver}/",
        readme_next,
    )
    if readme_next != readme_src:
        with open("README.md", "w", encoding="utf-8") as f:
            f.write(readme_next)

print(raw_ver, end="")
PY
)"
  echo "0/4 Synchronized version: v${SYNCED_VERSION}"
fi

echo "1/4 Building production React UI & Tauri macOS .app bundle..."
if [[ -z "${IMP_EMBEDDED_ACOUSTID_API_KEY:-}" ]]; then
  for CAND_ENV in "${REPO_ROOT}/.env" "${REPO_ROOT}/../simp/.env" "${REPO_ROOT}/../imp/.env" "${HOME}/simp/.env"; do
    if [[ -f "${CAND_ENV}" ]]; then
      EMBED_ACOUSTID="$(ENV_FILE="${CAND_ENV}" "${PYTHON_BIN}" -c '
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
if [[ "${IMP_SKIP_UI_BUILD:-0}" != "1" || ! -f "${REPO_ROOT}/ui/dist/index.html" ]]; then
  npm --prefix ui run build
fi
./ui/node_modules/.bin/tauri build --bundles app

SRC_APP="${REPO_ROOT}/target/release/bundle/macos/Imp Librarian.app"
if [[ ! -d "${SRC_APP}" ]]; then
  echo "ERROR: Expected built bundle at ${SRC_APP}" >&2
  exit 1
fi

echo "2/4 Staging ${APP_BUNDLE}..."
mkdir -p "${REPO_ROOT}/dist"
rm -rf "${APP_BUNDLE}" "${ZIP_ARCHIVE}"
ditto "${SRC_APP}" "${APP_BUNDLE}"
xattr -cr "${APP_BUNDLE}" 2>/dev/null || true

# Resolve APPLE_NOTARIZE_PROFILE from environment or companion .env files
if [[ -z "${APPLE_NOTARIZE_PROFILE:-}" ]]; then
  for CAND_ENV in "${REPO_ROOT}/.env" "${REPO_ROOT}/../simp/.env" "${REPO_ROOT}/../imp/.env" "${HOME}/simp/.env"; do
    if [[ -f "${CAND_ENV}" ]]; then
      NOTARY_PROF="$(ENV_FILE="${CAND_ENV}" "${PYTHON_BIN}" -c '
import os
for line in open(os.environ["ENV_FILE"], encoding="utf-8"):
    line = line.strip()
    if line and not line.startswith("#") and "=" in line:
        k, v = line.split("=", 1)
        if k.strip() == "APPLE_NOTARIZE_PROFILE":
            print(v.strip().strip("\x27\x22"), end="")
            break
' 2>/dev/null || true)"
      if [[ -n "${NOTARY_PROF}" ]]; then
        export APPLE_NOTARIZE_PROFILE="${NOTARY_PROF}"
        break
      fi
    fi
  done
fi

echo "3/4 Code signing bundle with Hardened Runtime..."
SIGN_IDENTITY="${MACOS_CODESIGN_IDENTITY:-${EXPANDED_CODE_SIGN_IDENTITY:-}}"
SIGN_LABEL="${EXPANDED_CODE_SIGN_IDENTITY_NAME:-}"
SIGN_KEYCHAIN="${MACOS_CODESIGN_KEYCHAIN:-}"
LOGIN_KEYCHAIN="${HOME}/Library/Keychains/login.keychain-db"

if [[ -z "${SIGN_IDENTITY}" ]]; then
  KEYCHAIN_CANDIDATES=()
  if [[ -f "${LOGIN_KEYCHAIN}" ]]; then
    KEYCHAIN_CANDIDATES+=("${LOGIN_KEYCHAIN}")
  fi
  KEYCHAIN_CANDIDATES+=("")

  for KIND in "Developer ID Application" "Apple Development"; do
    for KC in "${KEYCHAIN_CANDIDATES[@]}"; do
      if [[ -n "${KC}" ]]; then
        IDENTITIES_OUT="$(security find-identity -v -p codesigning "${KC}" 2>/dev/null || true)"
      else
        IDENTITIES_OUT="$(security find-identity -v -p codesigning 2>/dev/null || true)"
      fi
      FOUND_HASH="$(printf '%s\n' "${IDENTITIES_OUT}" | awk -v kind="${KIND}" 'index($0, kind) {print $2; exit}')"
      if [[ -n "${FOUND_HASH}" ]]; then
        SIGN_IDENTITY="${FOUND_HASH}"
        SIGN_LABEL="$(printf '%s\n' "${IDENTITIES_OUT}" | awk -F'"' -v kind="${KIND}" 'index($0, kind) {print $2; exit}')"
        SIGN_KEYCHAIN="${KC}"
        break 2
      fi
    done
  done
fi

if [[ -z "${SIGN_IDENTITY}" ]]; then
  SIGN_IDENTITY="-"
  echo "   • Signing ad-hoc (-) with entitlements (no Apple Developer certificate in Keychain)"
  codesign --force --deep \
    --entitlements "${ENTITLEMENTS}" \
    --sign "${SIGN_IDENTITY}" \
    "${APP_BUNDLE}"
else
  echo "   • Signing with Keychain identity (Hardened Runtime): ${SIGN_LABEL:-${SIGN_IDENTITY}} (${SIGN_IDENTITY})"
  CODESIGN_ARGS=(
    --force --deep
    --options runtime
    --timestamp
    --entitlements "${ENTITLEMENTS}"
  )
  if [[ -n "${SIGN_KEYCHAIN}" ]]; then
    CODESIGN_ARGS+=(--keychain "${SIGN_KEYCHAIN}")
  fi
  CODESIGN_ARGS+=(--sign "${SIGN_IDENTITY}" "${APP_BUNDLE}")
  codesign "${CODESIGN_ARGS[@]}"
fi

codesign --verify --deep --strict "${APP_BUNDLE}"

echo "4/4 Creating archive and notarizing (if configured)..."
ditto -c -k --keepParent "${APP_BUNDLE}" "${ZIP_ARCHIVE}"

if [[ "${MACOS_SKIP_NOTARIZE:-0}" != "1" && -n "${APPLE_NOTARIZE_PROFILE:-}" && "${SIGN_IDENTITY}" != "-" ]]; then
  echo "   • Submitting ${ZIP_ARCHIVE} to Apple Notary Service (profile: ${APPLE_NOTARIZE_PROFILE})..."
  xcrun notarytool submit "${ZIP_ARCHIVE}" \
    --keychain-profile "${APPLE_NOTARIZE_PROFILE}" \
    --wait
  echo "   • Stapling notarization ticket to ${APP_BUNDLE}..."
  xcrun stapler staple "${APP_BUNDLE}"
  xcrun stapler validate "${APP_BUNDLE}"
  rm -f "${ZIP_ARCHIVE}"
  ditto -c -k --keepParent "${APP_BUNDLE}" "${ZIP_ARCHIVE}"
  echo "   • Repacked notarized + stapled ${ZIP_ARCHIVE}"
elif [[ "${MACOS_SKIP_NOTARIZE:-0}" == "1" ]]; then
  echo "   • Skipping Apple Notary Service submission (MACOS_SKIP_NOTARIZE=1)"
else
  echo "   • APPLE_NOTARIZE_PROFILE not configured; skipped notarization"
fi

echo "============================================================"
echo "✅ macOS Application Bundle Ready (${ARCH_SLUG}):"
echo "   • App Bundle:  ${APP_BUNDLE}"
echo "   • Release ZIP: ${ZIP_ARCHIVE}"
echo "============================================================"
