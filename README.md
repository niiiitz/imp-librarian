# IMP Librarian

**IMP Librarian** is a cross-platform native desktop companion application (**macOS, Linux, Windows**) for [IMP](https://github.com/niiiitz/imp).

It offloads heavy library management, audio identification, metadata/artwork repair, folder reorganization, and background enrichment from IMP — inspecting IMP's live caches and pushing clean updates back to IMP for instant consumption, while degrading gracefully to **Limited Offline Mode** when IMP is not running.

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
```
