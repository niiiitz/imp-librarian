#!/usr/bin/env bash
set -euo pipefail

# ==============================================================================
# Imp Librarian — Reliable GitHub Release Publisher (IPv4 + HTTP/1.1 Uploader)
# Avoids Go HTTP/2 + IPv6 stalls in `gh release upload` and sets prerelease/latest
# flags cleanly from tag:
#   - Stable tags (e.g., v0.1.0)            -> prerelease=false, make_latest="true"
#   - Alpha/beta/rc tags (v0.1.0-alpha.1)   -> prerelease=true,  make_latest="false"
#
# Usage:
#   ./packaging/scripts/publish-github-release.sh <vX.Y.Z[-alpha.N]> [notes_file]
# ==============================================================================

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "${REPO_ROOT}"
export PATH="/usr/bin:/bin:/opt/homebrew/bin:/usr/local/bin:${PATH}"

TAG="${1:-}"
NOTES_FILE="${2:-}"

if [[ -z "${TAG}" ]]; then
  echo "Usage: $0 <vX.Y.Z[-alpha.N]> [notes_file]" >&2
  exit 1
fi

TAG="v${TAG#v}"
VERSION="${TAG#v}"

if [[ "${IMP_SKIP_BUILD:-0}" != "1" ]]; then
  if [[ "$(uname -s)" == "Darwin" ]]; then
    ./packaging/scripts/package-macos.sh "${VERSION}"
    if [[ "${IMP_UPLOAD_LOCAL_WINDOWS:-0}" == "1" ]]; then
      IMP_SKIP_UI_BUILD=1 ./packaging/scripts/package-windows.sh
    fi
    IMP_SKIP_UI_BUILD=1 ./packaging/scripts/package-linux.sh
  else
    ./packaging/scripts/package-linux.sh
  fi
fi

python3 - "${TAG}" "${NOTES_FILE}" <<'PY'
import json
import os
import re
import subprocess
import sys

tag = sys.argv[1]
notes_file = sys.argv[2] if len(sys.argv) > 2 else ""

notes = f"Imp Librarian {tag}"
if notes_file and os.path.isfile(notes_file):
    with open(notes_file, "r", encoding="utf-8") as f:
        notes = f.read()
else:
    try:
        commit_msg = subprocess.check_output(
            ["git", "log", "-1", "--format=## %s%n%n%b", tag], text=True
        ).strip()
        if commit_msg:
            notes = commit_msg
    except Exception:
        pass

token = os.environ.get("GH_TOKEN", "").strip()
if not token:
    try:
        token = subprocess.check_output(["gh", "auth", "token"], text=True).strip()
    except Exception:
        pass
for env_candidate in [".env", os.path.expanduser("~/simp/.env")]:
    if not token and os.path.isfile(env_candidate):
        for line in open(env_candidate, "r", encoding="utf-8"):
            line = line.strip()
            if line.startswith("GH_TOKEN="):
                token = line.split("=", 1)[1].strip().strip("'").strip('"')

if not token:
    print("ERROR: Could not resolve GitHub token from gh auth token or .env", file=sys.stderr)
    sys.exit(1)

repo = "niiiitz/imp-librarian"

def api_call(method, url, payload=None):
    cmd = [
        "curl", "-4", "--http1.1", "--retry", "3", "-sS",
        "-X", method,
        "-H", f"Authorization: Bearer {token}",
        "-H", "Accept: application/vnd.github+json",
    ]
    if payload is not None:
        cmd.extend(["-H", "Content-Type: application/json", "-d", json.dumps(payload)])
    cmd.append(url)
    out = subprocess.check_output(cmd, text=True)
    return json.loads(out) if out.strip() else {}

rel_raw = subprocess.check_output(
    [
        "curl", "-4", "--http1.1", "-sS",
        "-H", f"Authorization: Bearer {token}",
        "-H", "Accept: application/vnd.github+json",
        f"https://api.github.com/repos/{repo}/releases/tags/{tag}",
    ],
    text=True,
)
rel = json.loads(rel_raw)

rel_body = notes
if not notes_file and "body" in rel and rel["body"]:
    rel_body = rel["body"]

try:
    cur_branch = subprocess.check_output(
        ["git", "rev-parse", "--abbrev-ref", "HEAD"], text=True
    ).strip()
except Exception:
    cur_branch = ""
target_commitish = os.environ.get("IMP_TARGET_COMMITISH", "").strip() or (
    cur_branch if cur_branch and cur_branch != "HEAD" else "main"
)

is_prerelease = bool(re.search(r"-(?:alpha|beta|rc)\b", tag, re.IGNORECASE))
force_latest = os.environ.get("IMP_FORCE_LATEST", "0") == "1"
make_latest_val = "true" if (force_latest or not is_prerelease) else "false"
channel_desc = "Pre-release" if is_prerelease else "Latest Stable"

rel_payload = {
    "tag_name": tag,
    "target_commitish": target_commitish,
    "name": f"Imp Librarian {tag}",
    "body": rel_body,
    "draft": False,
    "prerelease": is_prerelease,
    "make_latest": make_latest_val,
}

if "id" in rel:
    rel_id = rel["id"]
    print(f"Updating existing release {tag} (ID {rel_id}, {channel_desc})...")
    rel = api_call(
        "PATCH",
        f"https://api.github.com/repos/{repo}/releases/{rel_id}",
        rel_payload,
    )
else:
    print(f"Creating release {tag} ({channel_desc})...")
    rel = api_call(
        "POST",
        f"https://api.github.com/repos/{repo}/releases",
        rel_payload,
    )
    rel_id = rel["id"]

existing_assets = {a["name"]: a["id"] for a in rel.get("assets", [])}

assets = [
    ("dist/Imp-Librarian-macos-arm64.zip", "application/zip"),
    ("dist/imp-librarian-linux-userland-x86_64.tar.gz", "application/gzip"),
    ("dist/Imp-Librarian-linux-x86_64.AppImage", "application/octet-stream"),
]
if os.environ.get("IMP_UPLOAD_LOCAL_WINDOWS", "0") == "1":
    assets.append(("dist/imp-librarian-windows-portable-x86_64.zip", "application/zip"))

for path, ctype in assets:
    if not os.path.isfile(path):
        print(f"Skipping missing asset {path}")
        continue
    name = os.path.basename(path)
    if name in existing_assets:
        print(f"Removing previous asset {name} ({existing_assets[name]})...")
        api_call("DELETE", f"https://api.github.com/repos/{repo}/releases/assets/{existing_assets[name]}")

    upload_url = f"https://uploads.github.com/repos/{repo}/releases/{rel_id}/assets?name={name}"
    print(f"Uploading {name} ({os.path.getsize(path)} bytes) over IPv4 HTTP/1.1...")
    res = subprocess.run(
        [
            "curl", "-4", "--http1.1", "--retry", "3", "--retry-all-errors",
            "-sS", "-X", "POST",
            "-H", f"Authorization: Bearer {token}",
            "-H", f"Content-Type: {ctype}",
            "--data-binary", f"@{path}",
            upload_url,
        ],
        capture_output=True,
        text=True,
    )
    if res.returncode != 0:
        print(f"ERROR: Failed uploading {name}: {res.stderr}", file=sys.stderr)
        sys.exit(1)
    uploaded = json.loads(res.stdout)
    print(f"  ✓ {uploaded.get('name')} ({uploaded.get('size')} bytes, state={uploaded.get('state')})")

print(f"✅ Release published: {rel.get('html_url', f'https://github.com/{repo}/releases/tag/{tag}')}")
PY
