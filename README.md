# IMP Librarian

**IMP Librarian** is a cross-platform native desktop companion application (**macOS, Linux, Windows**) for [IMP](https://github.com/niiiitz/imp).

[![Status: v0.1.0-alpha.1](https://img.shields.io/badge/status-v0.1.0--alpha.1-ff6a00?style=flat-square)](https://github.com/niiiitz/imp-librarian/releases)
[![Platforms: macOS | Windows | Bazzite / Linux](https://img.shields.io/badge/platforms-macOS%20%7C%20Windows%20%7C%20Linux-000000?style=flat-square)](#download-imp-librarian-v010-alpha1)

It offloads heavy library management, audio identification, metadata/artwork repair, folder reorganization, and background enrichment from IMP — inspecting IMP's live caches and pushing clean updates back to IMP for instant consumption, while degrading gracefully to **Limited Offline Mode** when IMP is not running.

## Download Imp Librarian (`v0.1.0-alpha.1`)

Grab the packaged release for your platform below (or browse **[All Releases](https://github.com/niiiitz/imp-librarian/releases)**):

| Platform | Package Download | Quick Install / Launch |
| :--- | :--- | :--- |
| **macOS (`Apple Silicon arm64`)** | **[`Imp-Librarian-macos-arm64.zip`](https://github.com/niiiitz/imp-librarian/releases/download/v0.1.0-alpha.1/Imp-Librarian-macos-arm64.zip)** | Unzip and drag **`Imp Librarian.app`** to `/Applications` *(Developer ID signed & Apple notarized)* |
| **Windows (`x86_64` Portable)** | **[`imp-librarian-windows-portable-x86_64.zip`](https://github.com/niiiitz/imp-librarian/releases/download/v0.1.0-alpha.1/imp-librarian-windows-portable-x86_64.zip)** | Unzip anywhere and launch **`Imp Librarian.exe`** *(zero-install portable folder)* |
| **Bazzite / SteamOS / Linux (`x86_64` AppImage)** | **[`Imp-Librarian-linux-x86_64.AppImage`](https://github.com/niiiitz/imp-librarian/releases/download/v0.1.0-alpha.1/Imp-Librarian-linux-x86_64.AppImage)** | Mark executable or add via Gear Lever *(native Tauri desktop app)* |
| **Bazzite / SteamOS / Linux (`x86_64` Userland)** | **[`imp-librarian-linux-userland-x86_64.tar.gz`](https://github.com/niiiitz/imp-librarian/releases/download/v0.1.0-alpha.1/imp-librarian-linux-userland-x86_64.tar.gz)** | Extract & run `./install-linux.sh` *(zero-root userland launcher + KDE desktop icon)* |

## Core Capabilities

1. **IMP Companion Bridge & Cache Inspector**: Reuses IMP authentication, guards against modifying actively playing tracks via `/ws`, inspects `library.db`, `lyrics.db`, `servicesCache.db`, and artwork caches, and pushes targeted path refreshes and pre-fetched enrichments back to IMP (`v1` live/offline compatible, full push on `v2`).
2. **Misplaced Artist Container & Split-Artist Rebuilder**: Scans local and SMB libraries for split artist folders, `feat.` folder leaks, and stranded `Unknown Artist` or misplaced `Various Artists` releases — rebuilding them into clean canonical artist containers.
3. **Two-Layer ISRC / Chromaprint Identity & Contextual Collection Solver**:
   - **Layer 1**: Async coroutines probe tags, compute Chromaprint acoustic fingerprints (`symphonia` + `rusty-chromaprint`), and hydrate canonical ISRC & multi-release memberships from AcoustID, MusicBrainz, and Apple Music Catalog.
   - **Layer 2**: Scores candidate albums/collections in the context of what you *actually own* while protecting intact studio albums from being cannibalized.
4. **Metadata, Artwork & Two-Tier Collection Enricher**: Single/bulk `lofty` tag & cover-art editor plus Discogs and MusicBrainz release enrichment that aligns collection-level metadata (`Album`, `Album Artist`, `Year`, `Cover Art`) while preserving track-level `Artist` and `Composer` credits.
5. **Unified Staging, Non-Destructive Safety & Persistent Undo**: Every change previews clearly (**`Old Artwork → New Artwork`**, **`Old Path → New Path`**, **`Old Tags → New Tags`**) with preflight checks, **zero audio file deletion**, SMB-safe atomic moves, junk cleanup, and full portable Undo Journals.

## Quick Start

```bash
# Launch the Tauri v2 desktop workbench in dev mode
npm run dev
# or:
make dev

# Run workspace unit tests & strict Clippy
npm test
npm run clippy

# Build release packages
make package-macos     # dist/Imp Librarian.app + dist/Imp-Librarian-macos-arm64.zip
make package-windows   # dist/imp-librarian-windows-portable-x86_64.zip
make package-linux     # dist/imp-librarian-linux-userland-x86_64.tar.gz
make package-all
```
