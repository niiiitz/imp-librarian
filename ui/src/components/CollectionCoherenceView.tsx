import React, { useEffect, useMemo, useState } from 'react';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import {
  CatalogReleaseSummary,
  CollectionCoherenceProposal,
  DeepCatalogRecommendation,
  DeepCatalogScanProgress,
  DeepCatalogScanSummary,
  fetchDeepCatalogScanStatus,
  importFolderToLibrary,
  lookupCollectionReleases,
  previewCollectionRelease,
  ReleaseEnrichmentPreview,
  revealPathInOs,
  runDeepCatalogScan,
  StagedOperationInput,
  startFullLibraryDeepScan,
  stopFullLibraryDeepScan,
} from '../api';

interface CollectionCoherenceViewProps {
  proposals: CollectionCoherenceProposal[];
  loading: boolean;
  onRefresh: () => void;
  onStage: (items: StagedOperationInput[]) => void;
  onDismiss: (clusterKey: string) => void;
  onOpenEmptyFolders?: () => void;
  onOpenCollections?: (query: string) => void;
}

function isDjMixProposal(p: CollectionCoherenceProposal): boolean {
  const lower = p.canonical_album.toLowerCase();
  return (
    lower.includes('mixed by') ||
    lower.includes('dj mix') ||
    lower.includes('in the mix') ||
    lower.includes('compiled by')
  );
}

function isSeriesOrEditionProposal(p: CollectionCoherenceProposal): boolean {
  return (
    p.cluster_key.startsWith('series|') ||
    p.cluster_key.startsWith('ost_edition|') ||
    p.cluster_key.startsWith('ost_franchise|')
  );
}

function getActualParentFolderName(p: CollectionCoherenceProposal): string | null {
  const firstOp = p.align_and_consolidate_top_level_operations[0];
  if (!firstOp) return null;
  const rel = firstOp.old_path.startsWith(p.mount_root)
    ? firstOp.old_path.slice(p.mount_root.length).replace(/^\/+/, '')
    : firstOp.old_path;
  const parts = rel.split('/');
  // Needs at least `<ParentFolder>/<AlbumFolder>/<TrackFile>` (3 segments) to be nested inside a parent folder
  return parts.length >= 3 ? parts[0] : null;
}

function isComposerBucketedOstProposal(p: CollectionCoherenceProposal): boolean {
  return (
    p.is_ost_or_compilation &&
    !isDjMixProposal(p) &&
    !isSeriesOrEditionProposal(p) &&
    p.align_metadata_operations.length === 0 &&
    p.align_and_consolidate_top_level_operations.length > 0 &&
    getActualParentFolderName(p) !== null
  );
}

export const CollectionCoherenceView: React.FC<CollectionCoherenceViewProps> = ({
  proposals,
  loading,
  onRefresh,
  onStage,
  onDismiss,
  onOpenEmptyFolders,
  onOpenCollections,
}) => {
  const [viewMode, setViewMode] = useState<'shelves' | 'list'>('shelves');
  const [search, setSearch] = useState('');
  const [filterKind, setFilterKind] = useState<
    'all' | 'series' | 'composer_ost' | 'dj_mix' | 'ost' | 'art_donor' | 'scattered'
  >('all');

  // Active collection selected in the sticky right-hand Collection Workbench Drawer
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const selectedProposal = useMemo(
    () => proposals.find((p) => p.id === selectedId) ?? null,
    [proposals, selectedId],
  );

  // Discogs + MusicBrainz lookup state inside the Collection Workbench Drawer
  const [customLookupQuery, setCustomLookupQuery] = useState('');
  const [searchingCatalog, setSearchingCatalog] = useState(false);
  const [discogsAuthed, setDiscogsAuthed] = useState<boolean | null>(null);
  const [catalogResults, setCatalogResults] = useState<CatalogReleaseSummary[]>([]);
  const [catalogError, setCatalogError] = useState<string | null>(null);

  const [previewingReleaseId, setPreviewingReleaseId] = useState<string | null>(null);
  const [activePreview, setActivePreview] = useState<ReleaseEnrichmentPreview | null>(null);

  // Import Folder to Managed Root state
  const [importingFolder, setImportingFolder] = useState(false);
  const [importBanner, setImportBanner] = useState<string | null>(null);

  // Second-Pass Deep Catalog Quality Scan state (Single-artist or Full-Library Background Job)
  const [deepArtistFilter, setDeepArtistFilter] = useState('');
  const [runningDeepScan, setRunningDeepScan] = useState(false);
  const [deepProgress, setDeepProgress] = useState<DeepCatalogScanProgress | null>(null);
  const [deepSummary, setDeepSummary] = useState<DeepCatalogScanSummary | null>(null);
  const [deepRecommendations, setDeepRecommendations] = useState<DeepCatalogRecommendation[]>([]);
  const [deepScanError, setDeepScanError] = useState<string | null>(null);

  // Poll background full-library deep scan status when active
  useEffect(() => {
    let mounted = true;
    const checkInitial = async () => {
      try {
        const res = await fetchDeepCatalogScanStatus();
        if (mounted && res.ok) {
          setDeepProgress(res.progress);
          setDeepSummary(res.progress.summary ?? null);
          if (res.progress.recommendations.length > 0) {
            setDeepRecommendations(res.progress.recommendations);
          }
        }
      } catch {
        // ignore
      }
    };
    void checkInitial();
    return () => {
      mounted = false;
    };
  }, []);

  useEffect(() => {
    if (!deepProgress?.active) return;
    const timer = window.setInterval(async () => {
      try {
        const res = await fetchDeepCatalogScanStatus();
        if (res.ok) {
          setDeepProgress(res.progress);
          if (res.progress.summary !== undefined) {
            setDeepSummary(res.progress.summary ?? null);
          }
          setDeepRecommendations(res.progress.recommendations);
        }
      } catch {
        // ignore transient error
      }
    }, 1000);
    return () => window.clearInterval(timer);
  }, [deepProgress?.active]);

  const handleRunDeepScan = async (artistOverride?: string) => {
    // Stop any running background full-library scan so it doesn't overwrite our targeted artist results
    if (deepProgress?.active) {
      try {
        const stopped = await stopFullLibraryDeepScan();
        if (stopped.ok) setDeepProgress(stopped.progress);
      } catch {
        // ignore
      }
    }
    setRunningDeepScan(true);
    setDeepScanError(null);
    setDeepSummary(null);
    setDeepRecommendations([]);
    try {
      const filt = (artistOverride ?? deepArtistFilter).trim();
      const res = await runDeepCatalogScan({
        artist_filter: filt || undefined,
        max_artists: filt ? 3 : 6,
      });
      if (!res.ok) {
        setDeepScanError(res.error || 'Deep Catalog Scan failed');
      } else {
        setDeepSummary(res.summary ?? null);
        setDeepRecommendations(res.recommendations);
        if (res.recommendations.length === 0 && !res.summary) {
          setDeepScanError(
            filt
              ? `No cross-album consolidation or misplaced tracks detected for "${filt}".`
              : 'No cross-album consolidation or misplaced tracks detected in sampled artists.',
          );
        }
      }
    } catch (e) {
      setDeepScanError(e instanceof Error ? e.message : 'Deep Catalog Scan failed');
    } finally {
      setRunningDeepScan(false);
    }
  };

  const handleStartFullLibraryDeepScan = async () => {
    setDeepScanError(null);
    try {
      const filt = deepArtistFilter.trim();
      const res = await startFullLibraryDeepScan({
        artist_filter: filt || undefined,
        max_artists: filt ? 20 : 150,
      });
      if (!res.ok) {
        setDeepScanError(res.error || 'Failed to start Full-Library Deep Scan');
      } else {
        setDeepProgress(res.progress);
        setDeepSummary(res.progress.summary ?? null);
        setDeepRecommendations(res.progress.recommendations);
      }
    } catch (e) {
      setDeepScanError(e instanceof Error ? e.message : 'Failed to start Full-Library Deep Scan');
    }
  };

  const handleStopFullLibraryDeepScan = async () => {
    try {
      const res = await stopFullLibraryDeepScan();
      if (res.ok) {
        setDeepProgress(res.progress);
      }
    } catch {
      // ignore
    }
  };

  const filtered = useMemo(() => {
    const q = search.trim().toLowerCase();
    return proposals.filter((p) => {
      if (filterKind === 'series' && !isSeriesOrEditionProposal(p)) return false;
      if (filterKind === 'composer_ost' && !isComposerBucketedOstProposal(p)) return false;
      if (filterKind === 'dj_mix' && !isDjMixProposal(p)) return false;
      if (filterKind === 'ost' && !p.is_ost_or_compilation) return false;
      if (filterKind === 'art_donor' && !(p.has_artwork_donor && p.missing_artwork_count > 0))
        return false;
      if (filterKind === 'scattered' && p.distinct_directories <= 1) return false;
      if (q) {
        const hay = `${p.canonical_album} ${p.canonical_album_artist} ${p.summary_line}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [proposals, search, filterKind]);

  // Group into Imp-style shelves
  const shelves = useMemo(() => {
    const seriesAndEditions = filtered.filter((p) => isSeriesOrEditionProposal(p));
    const composerBucketedOsts = filtered.filter((p) => isComposerBucketedOstProposal(p));
    const djMixes = filtered.filter(
      (p) => !isSeriesOrEditionProposal(p) && !isComposerBucketedOstProposal(p) && isDjMixProposal(p),
    );
    const osts = filtered.filter(
      (p) =>
        !isSeriesOrEditionProposal(p) &&
        !isComposerBucketedOstProposal(p) &&
        !isDjMixProposal(p) &&
        p.is_ost_or_compilation,
    );
    const scatteredAlbums = filtered.filter(
      (p) =>
        !isSeriesOrEditionProposal(p) &&
        !isComposerBucketedOstProposal(p) &&
        !isDjMixProposal(p) &&
        !p.is_ost_or_compilation &&
        p.distinct_directories > 1,
    );
    const metadataGaps = filtered.filter(
      (p) =>
        !isSeriesOrEditionProposal(p) &&
        !isComposerBucketedOstProposal(p) &&
        !isDjMixProposal(p) &&
        !p.is_ost_or_compilation &&
        p.distinct_directories <= 1,
    );
    return [
      {
        key: 'series',
        title: 'Multi-Volume Series, Multi-Disc Sets & Related OST Editions',
        subtitle:
          'Groups multi-volume series and related OST editions under a shared parent directory or consolidates split CD 1 / CD 2 sets',
        items: seriesAndEditions,
      },
      {
        key: 'composer_ost',
        title: 'OSTs Bucketed Under Composer / Studio Folders → Promote to Top-Level /<OST Album>/',
        subtitle:
          'Game & film soundtracks currently nested inside a composer or studio directory that can be promoted to /<OST Album>/ while preserving Composer in metadata',
        items: composerBucketedOsts,
      },
      {
        key: 'dj',
        title: 'DJ Mixes & Electronic Compilations (Discogs-Ready)',
        subtitle:
          'Preserves individual track Artist & Composer tags while grouping the album under the DJ Mixer / Compiler',
        items: djMixes,
      },
      {
        key: 'ost',
        title: 'Soundtracks, Game Rips & Multi-Artist OSTs (Metadata & Artwork Alignment)',
        subtitle:
          'Aligns Album Artist, Release Year, Track/Disc #, and sibling Cover Art across soundtracks',
        items: osts,
      },
      {
        key: 'scattered',
        title: 'Multi-Folder Artist Albums',
        subtitle: 'Single-artist releases split across multiple directories on disk',
        items: scatteredAlbums,
      },
      {
        key: 'gaps',
        title: 'Albums Needing Year, Track #, or Sibling Cover Art',
        subtitle:
          'Established folders where a subset of tracks is missing consensus release year, track/disc numbers, or sibling embedded artwork',
        items: metadataGaps,
      },
    ].filter((s) => s.items.length > 0);
  }, [filtered]);

  const handleSelectCollection = (p: CollectionCoherenceProposal) => {
    setSelectedId(p.id);
    setCustomLookupQuery(p.canonical_album);
    setCatalogResults([]);
    setCatalogError(null);
    setActivePreview(null);
  };

  const handleRunCatalogLookup = async (p: CollectionCoherenceProposal, queryOverride?: string) => {
    setSearchingCatalog(true);
    setCatalogError(null);
    setActivePreview(null);
    try {
      const q = (queryOverride ?? customLookupQuery).trim() || p.canonical_album;
      const res = await lookupCollectionReleases({
        album: q,
        artist: p.canonical_album_artist,
      });
      if (!res.ok) {
        setCatalogError(res.error || 'Catalog lookup failed');
      } else {
        setDiscogsAuthed(res.discogs_authenticated);
        setCatalogResults(res.releases);
        if (res.releases.length === 0) {
          setCatalogError(
            'No matching releases found. Try pasting a Discogs release URL (e.g. https://www.discogs.com/release/12858) or shorter title.',
          );
        }
      }
    } catch (e) {
      setCatalogError(e instanceof Error ? e.message : 'Catalog lookup error');
    } finally {
      setSearchingCatalog(false);
    }
  };

  const handlePreviewRelease = async (
    p: CollectionCoherenceProposal,
    rel: CatalogReleaseSummary,
  ) => {
    const key = `${rel.provider}:${rel.release_id}`;
    setPreviewingReleaseId(key);
    setCatalogError(null);
    try {
      const res = await previewCollectionRelease({
        provider: rel.provider,
        release_id: rel.release_id,
        album_title: p.canonical_album,
        mount_root: p.mount_root,
        is_ost_top_level: p.is_ost_or_compilation && !isDjMixProposal(p),
      });
      if (!res.ok) {
        setCatalogError(res.error || 'Failed to build release preview');
      } else {
        setActivePreview(res.preview);
      }
    } catch (e) {
      setCatalogError(e instanceof Error ? e.message : 'Release preview failed');
    } finally {
      setPreviewingReleaseId(null);
    }
  };

  const handleImportFolder = async (stageToManagedRoot: boolean) => {
    let chosenPath: string | null = null;
    try {
      const selected = await openDialog({ directory: true, multiple: false });
      if (typeof selected === 'string' && selected.trim()) {
        chosenPath = selected.trim();
      }
    } catch {
      const typed = window.prompt(
        'Enter folder path to import into the active library root:',
      );
      if (typed && typed.trim()) {
        chosenPath = typed.trim();
      }
    }
    if (!chosenPath) return;

    setImportingFolder(true);
    setImportBanner(null);
    try {
      const res = await importFolderToLibrary({
        source_path: chosenPath,
        stage_move_to_managed_root: stageToManagedRoot,
      });
      if (!res.ok) {
        setImportBanner(`Import failed: ${res.error}`);
      } else {
        setImportBanner(
          `Imported ${res.tracks_scanned} tracks from ${chosenPath}.${
            res.staged_count > 0
              ? ` Staged ${res.staged_count} move operations into managed root ${res.managed_root}.`
              : ''
          }`,
        );
        onRefresh();
      }
    } catch (e) {
      setImportBanner(e instanceof Error ? e.message : 'Import failed');
    } finally {
      setImportingFolder(false);
    }
  };

  return (
    <div>
      {/* Brock Lee Mascot Hero & Shelves Toolbar */}
      <div
        className="card"
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: 16,
          background:
            'linear-gradient(135deg, rgba(20, 26, 36, 0.96), rgba(18, 42, 46, 0.88))',
          borderColor: 'rgba(46, 196, 182, 0.35)',
          marginBottom: 14,
        }}
      >
        <div style={{ display: 'flex', alignItems: 'center', gap: 14 }}>
          <img
            src="/brock-lee-card-wave.png"
            alt="Brock Lee surfing the catalog card wave"
            style={{
              width: 74,
              height: 74,
              borderRadius: 12,
              objectFit: 'cover',
              border: '1px solid rgba(46, 196, 182, 0.5)',
              flexShrink: 0,
            }}
          />
          <div>
            <div className="row-gap" style={{ flexWrap: 'wrap' }}>
              <h2 style={{ margin: 0, fontSize: 16 }}>
                Imp-Style Collection Shelves &amp; Two-Tier Metadata Enricher ({proposals.length})
              </h2>
              <span className="pill ok">Discogs + MusicBrainz Connected</span>
              <span className="pill accent">Two-Tier Track/Composer Guard</span>
            </div>
            <p className="muted" style={{ margin: '4px 0 0', fontSize: 12 }}>
              Browse your library as visual collection tiles. Align collection-level{' '}
              <strong>Album Artist</strong>, <strong>Year</strong>, and <strong>Cover Art</strong>{' '}
              via local consensus or <strong>Discogs / MusicBrainz</strong> without ever clobbering
              per-track <strong>Artist</strong> or <strong>Composer</strong> tags.
            </p>
          </div>
        </div>

        <div className="row-gap" style={{ flexWrap: 'wrap', justifyContent: 'flex-end' }}>
          <button
            className="btn"
            onClick={() => void handleImportFolder(true)}
            disabled={importingFolder}
            title="Scan an external folder and stage organization into the active library root"
          >
            {importingFolder ? 'Importing…' : 'Import Folder to Library'}
          </button>
          {onOpenEmptyFolders && (
            <button className="btn" onClick={onOpenEmptyFolders}>
              Clean Empty Folders
            </button>
          )}
          <button className="btn" onClick={onRefresh} disabled={loading}>
            {loading ? 'Auditing…' : 'Quick Local Audit (<1s)'}
          </button>
        </div>
      </div>

      {/* Quick Scan vs. Deep Catalog Quality Scan Bar */}
      <div
        className="card"
        style={{
          marginBottom: 14,
          borderColor: 'rgba(245, 158, 11, 0.38)',
          background: 'rgba(20, 24, 34, 0.92)',
        }}
      >
        <div
          style={{
            display: 'flex',
            justifyContent: 'space-between',
            alignItems: 'center',
            gap: 12,
            flexWrap: 'wrap',
          }}
        >
          <div>
            <div className="row-gap">
              <strong style={{ fontSize: 13.5 }}>
                Second-Pass Deep Catalog Quality Scan (Discogs + MusicBrainz Tracklists)
              </strong>
              <span className="pill warn">Cross-Folder Release Verification</span>
            </div>
            <div className="muted" style={{ fontSize: 11.5, marginTop: 3 }}>
              Compares owned tracks across an artist&apos;s folders against official Discogs &amp;
              MusicBrainz tracklists to spot <strong>Greatest Hits / Compilation consolidation</strong>,{' '}
              <strong>Studio Album Reassociation</strong>, and{' '}
              <strong>Misplaced Tracks</strong> sitting in an album where the song never appeared.
            </div>
          </div>

          <div className="row-gap" style={{ flexWrap: 'wrap' }}>
            <input
              className="input"
              style={{ width: 220 }}
              placeholder="Filter by artist or album name…"
              value={deepArtistFilter}
              onChange={(e) => setDeepArtistFilter(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  void handleRunDeepScan();
                }
              }}
            />
            <button
              className="btn"
              disabled={runningDeepScan || deepProgress?.active}
              onClick={() => void handleRunDeepScan()}
            >
              {runningDeepScan ? 'Querying…' : 'Quick Deep Sample'}
            </button>
            {deepProgress?.active ? (
              <button className="btn" onClick={() => void handleStopFullLibraryDeepScan()}>
                Stop Full Scan ({deepProgress.processed_artists}/{deepProgress.total_artists})
              </button>
            ) : (
              <button
                className="btn primary"
                disabled={runningDeepScan}
                onClick={() => void handleStartFullLibraryDeepScan()}
              >
                Run Full-Library Deep Scan (All Candidate Artists)
              </button>
            )}
          </div>
        </div>

        {deepProgress && (deepProgress.active || deepProgress.processed_artists > 0) && (
          <div style={{ marginTop: 10 }}>
            <div
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                fontSize: 11.5,
                marginBottom: 4,
              }}
            >
              <span>{deepProgress.message}</span>
              <span>
                {deepProgress.total_artists > 0
                  ? `${deepProgress.processed_artists} / ${deepProgress.total_artists} artists (${Math.round(
                      (deepProgress.processed_artists / deepProgress.total_artists) * 100,
                    )}%)`
                  : ''}
              </span>
            </div>
            {deepProgress.total_artists > 0 && (
              <div
                style={{
                  height: 6,
                  background: '#14171f',
                  borderRadius: 999,
                  overflow: 'hidden',
                }}
              >
                <div
                  style={{
                    height: '100%',
                    width: `${Math.min(
                      100,
                      Math.round(
                        (deepProgress.processed_artists / deepProgress.total_artists) * 100,
                      ),
                    )}%`,
                    background: 'var(--accent)',
                    transition: 'width 0.3s ease',
                  }}
                />
              </div>
            )}
          </div>
        )}

        {deepSummary && !deepProgress?.active && deepRecommendations.length === 0 && (
          <div
            className="diff-box"
            style={{
              marginTop: 10,
              fontSize: 11.5,
              borderColor:
                deepSummary.matched_tracks > 0
                  ? 'rgba(46, 196, 182, 0.4)'
                  : 'rgba(245, 158, 11, 0.45)',
              background:
                deepSummary.matched_tracks > 0
                  ? 'rgba(46, 196, 182, 0.08)'
                  : 'rgba(245, 158, 11, 0.08)',
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
              gap: 10,
              flexWrap: 'wrap',
            }}
          >
            <div>
              <div>{deepSummary.note}</div>
              {deepSummary.sample_matched_albums.length > 0 && (
                <div className="muted" style={{ fontSize: 11, marginTop: 3 }}>
                  Matched: {deepSummary.sample_matched_albums.join(', ')}
                </div>
              )}
            </div>
            {deepSummary.matched_tracks > 0 && onOpenCollections && (
              <button
                className="btn primary"
                style={{ fontSize: 11.5 }}
                onClick={() =>
                  onOpenCollections(
                    deepSummary.query || deepArtistFilter.trim() || deepSummary.sample_matched_albums[0] || '',
                  )
                }
              >
                Open in Collections &amp; Metadata →
              </button>
            )}
          </div>
        )}

        {deepScanError && (
          <div className="diff-box" style={{ marginTop: 10, fontSize: 11.5 }}>
            {deepScanError}
          </div>
        )}

        {deepRecommendations.length > 0 && (
          <div style={{ marginTop: 12, display: 'flex', flexDirection: 'column', gap: 10 }}>
            {deepRecommendations.map((rec) => (
              <div
                key={rec.id}
                className="diff-box"
                style={{
                  borderColor:
                    rec.kind === 'misplaced_track_in_album'
                      ? 'rgba(248, 113, 113, 0.45)'
                      : 'rgba(46, 196, 182, 0.45)',
                  background: 'rgba(15, 20, 28, 0.9)',
                }}
              >
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'flex-start',
                    gap: 12,
                    flexWrap: 'wrap',
                  }}
                >
                  <div style={{ flex: 1, minWidth: 260 }}>
                    <div className="row-gap" style={{ flexWrap: 'wrap', marginBottom: 4 }}>
                      <span
                        className={`pill ${
                          rec.kind === 'misplaced_track_in_album'
                            ? 'danger'
                            : rec.kind === 'studio_album_reassociation'
                              ? 'accent'
                              : 'ok'
                        }`}
                      >
                        {rec.kind === 'misplaced_track_in_album'
                          ? 'Misplaced Track in Album'
                          : rec.kind === 'studio_album_reassociation'
                            ? 'Studio Album Reassociation'
                            : 'Compilation / Greatest Hits Consolidation'}
                      </span>
                      <span className="pill accent">
                        {rec.provider.toUpperCase()} #{rec.release_id}
                      </span>
                      {rec.release_year && <span className="pill">{rec.release_year}</span>}
                      <span className="pill">
                        {rec.final_owned_count} / {rec.catalog_total_tracks} official tracks owned
                      </span>
                    </div>
                    <div style={{ fontWeight: 700, fontSize: 13.5 }}>{rec.summary_headline}</div>
                    <div className="muted" style={{ fontSize: 11.5, marginTop: 3 }}>
                      {rec.explanation}
                    </div>
                  </div>

                  <div className="row-gap">
                    {rec.matched_tracks[0] && (
                      <button
                        className="btn"
                        onClick={() => void revealPathInOs(rec.matched_tracks[0].path)}
                      >
                        Reveal
                      </button>
                    )}
                    <button
                      className="btn primary"
                      onClick={() => onStage(rec.operations)}
                    >
                      Stage {rec.kind === 'misplaced_track_in_album' ? 'Fix' : 'Consolidation'} (
                      {rec.operations.length})
                    </button>
                  </div>
                </div>

                <div
                  style={{
                    marginTop: 8,
                    display: 'grid',
                    gridTemplateColumns: 'repeat(auto-fill, minmax(250px, 1fr))',
                    gap: 6,
                  }}
                >
                  {rec.matched_tracks
                    .filter((mt) => mt.is_from_other_folder || rec.matched_tracks.length <= 6)
                    .map((mt) => (
                      <div
                        key={mt.path}
                        style={{
                          fontSize: 11,
                          padding: '5px 8px',
                          borderRadius: 6,
                          background: mt.is_from_other_folder
                            ? 'rgba(245, 158, 11, 0.12)'
                            : 'rgba(255,255,255,0.04)',
                          border: '1px solid rgba(255,255,255,0.07)',
                        }}
                      >
                        <strong>
                          #{mt.catalog_track_number ?? '?'} {mt.catalog_title}
                        </strong>
                        <div className="muted" style={{ fontSize: 10 }}>
                          {mt.is_from_other_folder
                            ? `From "${mt.current_album}" (Track #${mt.current_track_number ?? '?'}) -> "${rec.target_album}"`
                            : `Already in "${rec.target_album}"`}
                        </div>
                      </div>
                    ))}
                </div>
              </div>
            ))}
          </div>
        )}
      </div>

      {importBanner && (
        <div
          className="offline-banner"
          style={{
            marginBottom: 12,
            background: 'rgba(46, 196, 182, 0.14)',
            borderColor: 'rgba(46, 196, 182, 0.4)',
            color: '#a7f3d0',
          }}
        >
          <span>{importBanner}</span>
          <button className="btn" onClick={() => setImportBanner(null)}>
            Dismiss
          </button>
        </div>
      )}

      {/* Filter & View Mode Bar */}
      <div
        className="row-gap"
        style={{
          marginBottom: 14,
          justifyContent: 'space-between',
          flexWrap: 'wrap',
        }}
      >
        <div className="row-gap" style={{ flexWrap: 'wrap' }}>
          <button
            className={`btn ${filterKind === 'all' ? 'primary' : ''}`}
            onClick={() => setFilterKind('all')}
          >
            All Collections ({proposals.length})
          </button>
          <button
            className={`btn ${filterKind === 'series' ? 'primary' : ''}`}
            onClick={() => setFilterKind('series')}
          >
            Multi-Volume &amp; OST Pairs (
            {proposals.filter((p) => isSeriesOrEditionProposal(p)).length})
          </button>
          <button
            className={`btn ${filterKind === 'composer_ost' ? 'primary' : ''}`}
            onClick={() => setFilterKind('composer_ost')}
          >
            Composer-Bucketed OSTs (
            {proposals.filter((p) => isComposerBucketedOstProposal(p)).length})
          </button>
          <button
            className={`btn ${filterKind === 'dj_mix' ? 'primary' : ''}`}
            onClick={() => setFilterKind('dj_mix')}
          >
            DJ Mixes ({proposals.filter((p) => isDjMixProposal(p)).length})
          </button>
          <button
            className={`btn ${filterKind === 'ost' ? 'primary' : ''}`}
            onClick={() => setFilterKind('ost')}
          >
            All OSTs ({proposals.filter((p) => p.is_ost_or_compilation).length})
          </button>
          <button
            className={`btn ${filterKind === 'scattered' ? 'primary' : ''}`}
            onClick={() => setFilterKind('scattered')}
          >
            Multi-Folder Scattered ({proposals.filter((p) => p.distinct_directories > 1).length})
          </button>
          <button
            className={`btn ${filterKind === 'art_donor' ? 'primary' : ''}`}
            onClick={() => setFilterKind('art_donor')}
          >
            Sibling Art Donor (
            {proposals.filter((p) => p.has_artwork_donor && p.missing_artwork_count > 0).length})
          </button>
        </div>

        <div className="row-gap">
          <input
            className="input"
            style={{ width: 230 }}
            placeholder="Filter collections by album or artist…"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
          />
          <button
            className={`btn ${viewMode === 'shelves' ? 'primary' : ''}`}
            onClick={() => setViewMode('shelves')}
          >
            Tiled Shelves
          </button>
          <button
            className={`btn ${viewMode === 'list' ? 'primary' : ''}`}
            onClick={() => setViewMode('list')}
          >
            Detailed List
          </button>
        </div>
      </div>

      {/* Main Layout: Left Shelves/List + Right Sticky Collection Workbench Drawer */}
      <div
        style={{
          display: 'grid',
          gridTemplateColumns: selectedProposal ? '1fr 430px' : '1fr',
          gap: 16,
          alignItems: 'start',
        }}
      >
        <div>
          {filtered.length === 0 ? (
            <div className="card muted">
              {loading
                ? 'Auditing collection coherence…'
                : 'No collection coherence gaps matching filter.'}
            </div>
          ) : viewMode === 'shelves' ? (
            shelves.map((shelf) => (
              <div key={shelf.key} style={{ marginBottom: 22 }}>
                <div style={{ marginBottom: 8 }}>
                  <div className="row-gap">
                    <h3 style={{ margin: 0, fontSize: 14 }}>{shelf.title}</h3>
                    <span className="pill">{shelf.items.length} collections</span>
                  </div>
                  <div className="muted" style={{ fontSize: 11.5 }}>
                    {shelf.subtitle}
                  </div>
                </div>

                <div
                  style={{
                    display: 'grid',
                    gridTemplateColumns: 'repeat(auto-fill, minmax(255px, 1fr))',
                    gap: 12,
                  }}
                >
                  {shelf.items.slice(0, 60).map((p) => {
                    const isSelected = p.id === selectedId;
                    const djMix = isDjMixProposal(p);
                    const seriesOrEd = isSeriesOrEditionProposal(p);
                    const compOst = isComposerBucketedOstProposal(p);
                    return (
                      <div
                        key={p.id}
                        className="card"
                        onClick={() => handleSelectCollection(p)}
                        style={{
                          margin: 0,
                          cursor: 'pointer',
                          borderColor: isSelected
                            ? 'var(--accent)'
                            : seriesOrEd
                              ? 'rgba(46, 196, 182, 0.45)'
                              : compOst
                                ? 'rgba(167, 139, 250, 0.45)'
                                : djMix
                                  ? 'rgba(245, 158, 11, 0.35)'
                                  : undefined,
                          background: isSelected
                            ? 'rgba(46, 196, 182, 0.10)'
                            : 'var(--bg-card)',
                          display: 'flex',
                          flexDirection: 'column',
                          justifyContent: 'space-between',
                          gap: 10,
                          transition: 'border-color 0.15s ease, transform 0.1s ease',
                        }}
                      >
                        <div>
                          <div
                            style={{
                              display: 'flex',
                              justifyContent: 'space-between',
                              alignItems: 'flex-start',
                              gap: 8,
                              marginBottom: 6,
                            }}
                          >
                            <span
                              className={`pill ${
                                seriesOrEd
                                  ? 'ok'
                                  : compOst
                                    ? 'warn'
                                    : djMix
                                      ? 'warn'
                                      : p.is_ost_or_compilation
                                        ? 'accent'
                                        : 'ok'
                              }`}
                              style={{ fontSize: 10 }}
                            >
                              {seriesOrEd
                                ? 'Multi-Volume / Edition Group'
                                : compOst
                                  ? `From /${getActualParentFolderName(p)}/ → /${p.canonical_album}/`
                                  : djMix
                                    ? 'DJ Mix / Compiler'
                                    : p.is_ost_or_compilation
                                      ? 'Top-Level OST'
                                      : 'Artist Album'}
                            </span>
                            {p.consensus_year && (
                              <span className="pill" style={{ fontSize: 10 }}>
                                {p.consensus_year}
                              </span>
                            )}
                          </div>

                          <div
                            style={{
                              fontWeight: 700,
                              fontSize: 13.5,
                              lineHeight: 1.3,
                              marginBottom: 4,
                              wordBreak: 'break-word',
                            }}
                          >
                            {p.canonical_album}
                          </div>
                          {p.english_album_hint && (
                            <div
                              style={{
                                fontSize: 11.5,
                                color: '#fde68a',
                                fontWeight: 600,
                                marginBottom: 4,
                                wordBreak: 'break-word',
                              }}
                            >
                              EN: {p.english_album_hint}
                            </div>
                          )}
                          <div
                            style={{
                              fontSize: 12,
                              color: 'var(--accent)',
                              fontWeight: 600,
                              marginBottom: 6,
                            }}
                          >
                            {compOst
                              ? `Currently in /${getActualParentFolderName(p)}/ (Composer: ${p.canonical_album_artist}${
                                  p.english_artist_hint ? ` · ${p.english_artist_hint}` : ''
                                })`
                              : `${p.canonical_album_artist}${
                                  p.english_artist_hint ? ` (${p.english_artist_hint})` : ''
                                }`}
                          </div>

                          <div className="row-gap" style={{ flexWrap: 'wrap', gap: 4 }}>
                            <span className="pill" style={{ fontSize: 10 }}>
                              {p.total_tracks} tracks ({p.tracks_needing_update} to align)
                            </span>
                            {p.distinct_directories > 1 && (
                              <span className="pill warn" style={{ fontSize: 10 }}>
                                {p.distinct_directories} folders
                              </span>
                            )}
                            {p.has_artwork_donor && p.missing_artwork_count > 0 && (
                              <span className="pill ok" style={{ fontSize: 10 }}>
                                +{p.missing_artwork_count} sibling art
                              </span>
                            )}
                          </div>
                        </div>

                        <div
                          className="row-gap"
                          style={{
                            borderTop: '1px solid rgba(255,255,255,0.06)',
                            paddingTop: 8,
                            justifyContent: 'space-between',
                            flexWrap: 'wrap',
                            gap: 6,
                          }}
                          onClick={(e) => e.stopPropagation()}
                        >
                          <button
                            className="btn"
                            style={{ fontSize: 11, padding: '4px 8px' }}
                            onClick={() => {
                              handleSelectCollection(p);
                              void handleRunCatalogLookup(p, p.canonical_album);
                            }}
                          >
                            Discogs / MB Lookup
                          </button>
                          <div className="row-gap" style={{ flexWrap: 'wrap', gap: 4 }}>
                            {p.align_and_consolidate_english_operations &&
                              p.align_and_consolidate_english_operations.length > 0 && (
                                <button
                                  className="btn"
                                  style={{
                                    fontSize: 11,
                                    padding: '4px 8px',
                                    borderColor: 'rgba(253, 230, 138, 0.5)',
                                    color: '#fde68a',
                                  }}
                                  title={`Stage using English Title: /${p.english_album_hint || p.canonical_album}/`}
                                  onClick={() =>
                                    onStage(p.align_and_consolidate_english_operations!)
                                  }
                                >
                                  Stage English ({p.align_and_consolidate_english_operations.length})
                                </button>
                              )}
                            <button
                              className="btn primary"
                              style={{ fontSize: 11, padding: '4px 8px' }}
                              onClick={() =>
                                onStage(
                                  p.align_and_consolidate_top_level_operations.length > 0
                                    ? p.align_and_consolidate_top_level_operations
                                    : p.align_metadata_operations,
                                )
                              }
                            >
                              {compOst
                                ? `Promote JP (${p.align_and_consolidate_top_level_operations.length})`
                                : `Stage Align (${
                                    p.align_and_consolidate_top_level_operations.length ||
                                    p.align_metadata_operations.length
                                  })`}
                            </button>
                          </div>
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            ))
          ) : (
            /* Detailed List View */
            filtered.slice(0, 120).map((p) => (
              <div key={p.id} className="card">
                <div className="card-header">
                  <div>
                    <div className="row-gap" style={{ flexWrap: 'wrap' }}>
                      <strong>{p.canonical_album}</strong>
                      <span className="pill accent">
                        Album Artist: {p.canonical_album_artist}
                      </span>
                      {p.is_ost_or_compilation && (
                        <span className="pill warn">OST / Compilation</span>
                      )}
                      {p.consensus_year && <span className="pill">{p.consensus_year}</span>}
                      <span className="pill ok">
                        {p.tracks_needing_update} / {p.total_tracks} tracks need alignment
                      </span>
                      {p.distinct_directories > 1 && (
                        <span className="pill warn">
                          Scattered across {p.distinct_directories} folders
                        </span>
                      )}
                    </div>
                    <div className="muted" style={{ fontSize: 11.5, marginTop: 4 }}>
                      {p.summary_line}
                    </div>
                  </div>

                  <div className="row-gap" style={{ flexWrap: 'wrap' }}>
                    <button
                      className="btn"
                      onClick={() => {
                        handleSelectCollection(p);
                        void handleRunCatalogLookup(p, p.canonical_album);
                      }}
                    >
                      Discogs / MB Lookup
                    </button>
                    {p.sample_discrepancies[0] && (
                      <button
                        className="btn"
                        onClick={() => void revealPathInOs(p.sample_discrepancies[0].path)}
                      >
                        Reveal
                      </button>
                    )}
                    <button className="btn" onClick={() => onDismiss(p.cluster_key)}>
                      Dismiss
                    </button>
                    {p.align_metadata_operations.length > 0 && (
                      <button
                        className="btn"
                        onClick={() => onStage(p.align_metadata_operations)}
                      >
                        Stage Metadata Only ({p.align_metadata_operations.length})
                      </button>
                    )}
                    {p.align_and_consolidate_top_level_operations.length > 0 && (
                      <button
                        className="btn primary"
                        onClick={() => onStage(p.align_and_consolidate_top_level_operations)}
                      >
                        Stage Align + Consolidate (
                        {p.align_and_consolidate_top_level_operations.length})
                      </button>
                    )}
                  </div>
                </div>
              </div>
            ))
          )}
        </div>

        {/* Sticky Right-Hand Collection Workbench & Discogs/MusicBrainz Enricher Drawer */}
        {selectedProposal && (
          <aside
            className="card"
            style={{
              position: 'sticky',
              top: 12,
              maxHeight: 'calc(100vh - 120px)',
              overflowY: 'auto',
              margin: 0,
              border: '1px solid rgba(46, 196, 182, 0.45)',
            }}
          >
            <div
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                alignItems: 'flex-start',
                gap: 8,
                marginBottom: 10,
              }}
            >
              <div>
                <span className="pill accent" style={{ fontSize: 10 }}>
                  Collection Workbench
                </span>
                <h3 style={{ margin: '6px 0 2px', fontSize: 15 }}>
                  {selectedProposal.canonical_album}
                </h3>
                {selectedProposal.english_album_hint && (
                  <div
                    style={{
                      fontSize: 12,
                      color: '#fde68a',
                      fontWeight: 600,
                      marginBottom: 3,
                    }}
                  >
                    English Title: {selectedProposal.english_album_hint}
                  </div>
                )}
                <div style={{ fontSize: 12, color: 'var(--accent)', fontWeight: 600 }}>
                  {isComposerBucketedOstProposal(selectedProposal)
                    ? `Current Folder: /${getActualParentFolderName(selectedProposal)}/ (Composer: ${
                        selectedProposal.canonical_album_artist
                      }${
                        selectedProposal.english_artist_hint
                          ? ` · ${selectedProposal.english_artist_hint}`
                          : ''
                      })`
                    : `Canonical Container: ${selectedProposal.canonical_album_artist}${
                        selectedProposal.english_artist_hint
                          ? ` (${selectedProposal.english_artist_hint})`
                          : ''
                      }`}
                </div>
              </div>
              <button className="btn" onClick={() => setSelectedId(null)}>
                Close
              </button>
            </div>

            <div className="muted" style={{ fontSize: 11.5, marginBottom: 10 }}>
              {selectedProposal.summary_line}
            </div>

            {/* Quick Local Alignment Actions */}
            <div
              style={{
                display: 'flex',
                flexDirection: 'column',
                gap: 6,
                marginBottom: 14,
                paddingBottom: 12,
                borderBottom: '1px solid rgba(255,255,255,0.08)',
              }}
            >
              {selectedProposal.align_and_consolidate_top_level_operations.length > 0 && (
                <button
                  className="btn primary"
                  onClick={() =>
                    onStage(selectedProposal.align_and_consolidate_top_level_operations)
                  }
                >
                  {selectedProposal.is_ost_or_compilation && !isDjMixProposal(selectedProposal)
                    ? `Stage Promote / Consolidate to /${selectedProposal.canonical_album}/ (${selectedProposal.align_and_consolidate_top_level_operations.length})`
                    : `Stage Local Align + Consolidate to /${selectedProposal.canonical_album_artist}/ (${selectedProposal.align_and_consolidate_top_level_operations.length})`}
                </button>
              )}
              {selectedProposal.align_and_consolidate_english_operations &&
                selectedProposal.align_and_consolidate_english_operations.length > 0 && (
                  <button
                    className="btn"
                    style={{
                      borderColor: 'rgba(253, 230, 138, 0.5)',
                      color: '#fde68a',
                    }}
                    onClick={() =>
                      onStage(selectedProposal.align_and_consolidate_english_operations!)
                    }
                  >
                    Stage Promote with English Title → /
                    {selectedProposal.english_album_hint || selectedProposal.canonical_album}/ (
                    {selectedProposal.align_and_consolidate_english_operations.length})
                  </button>
                )}
              <div className="row-gap" style={{ flexWrap: 'wrap' }}>
                {selectedProposal.align_metadata_operations.length > 0 && (
                  <button
                    className="btn"
                    onClick={() => onStage(selectedProposal.align_metadata_operations)}
                  >
                    Stage Tags Only ({selectedProposal.align_metadata_operations.length})
                  </button>
                )}
                {selectedProposal.sample_discrepancies[0] && (
                  <button
                    className="btn"
                    onClick={() =>
                      void revealPathInOs(selectedProposal.sample_discrepancies[0].path)
                    }
                  >
                    Reveal in Finder
                  </button>
                )}
                <button
                  className="btn"
                  onClick={() => onDismiss(selectedProposal.cluster_key)}
                >
                  Dismiss Collection
                </button>
              </div>
            </div>

            {/* Discogs & MusicBrainz Catalog Lookup Box */}
            <div style={{ marginBottom: 14 }}>
              <div
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                  marginBottom: 6,
                }}
              >
                <strong style={{ fontSize: 12.5 }}>
                  Discogs &amp; MusicBrainz Release Enricher
                </strong>
                {discogsAuthed !== null && (
                  <span className={`pill ${discogsAuthed ? 'ok' : 'warn'}`} style={{ fontSize: 10 }}>
                    {discogsAuthed ? 'DISCOGS_TOKEN Active' : 'MusicBrainz Only'}
                  </span>
                )}
              </div>
              <div className="muted" style={{ fontSize: 11, marginBottom: 8 }}>
                Search by album title or paste a direct{' '}
                <code>discogs.com/release/...</code> URL or release ID:
              </div>
              <div className="row-gap" style={{ marginBottom: 8 }}>
                <input
                  className="input"
                  style={{ flex: 1 }}
                  value={customLookupQuery}
                  onChange={(e) => setCustomLookupQuery(e.target.value)}
                  placeholder="Album title or Discogs release URL / ID…"
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      void handleRunCatalogLookup(selectedProposal);
                    }
                  }}
                />
                <button
                  className="btn primary"
                  disabled={searchingCatalog}
                  onClick={() => void handleRunCatalogLookup(selectedProposal)}
                >
                  {searchingCatalog ? 'Searching…' : 'Search'}
                </button>
              </div>

              {catalogError && (
                <div className="diff-box" style={{ color: '#fca5a5', fontSize: 11.5 }}>
                  {catalogError}
                </div>
              )}

              {catalogResults.length > 0 && (
                <div style={{ display: 'flex', flexDirection: 'column', gap: 6, marginTop: 8 }}>
                  {catalogResults.map((rel) => {
                    const key = `${rel.provider}:${rel.release_id}`;
                    const isPreviewing = previewingReleaseId === key;
                    return (
                      <div
                        key={key}
                        className="diff-box"
                        style={{
                          display: 'flex',
                          justifyContent: 'space-between',
                          alignItems: 'center',
                          gap: 8,
                        }}
                      >
                        <div style={{ minWidth: 0, flex: 1 }}>
                          <div className="row-gap" style={{ flexWrap: 'wrap', gap: 4 }}>
                            <span
                              className={`pill ${
                                rel.provider === 'discogs' ? 'warn' : 'accent'
                              }`}
                              style={{ fontSize: 9.5 }}
                            >
                              {rel.provider.toUpperCase()} #{rel.release_id}
                            </span>
                            {rel.year && (
                              <span className="pill" style={{ fontSize: 9.5 }}>
                                {rel.year}
                              </span>
                            )}
                            {rel.label && (
                              <span className="pill" style={{ fontSize: 9.5 }}>
                                {rel.label}
                              </span>
                            )}
                          </div>
                          <div style={{ fontWeight: 600, fontSize: 12, marginTop: 3 }}>
                            {rel.album_artist} — {rel.title}
                          </div>
                          {(rel.english_title || rel.english_artist) && (
                            <div style={{ fontSize: 11, color: '#fde68a', marginTop: 2 }}>
                              EN: {rel.english_artist || rel.album_artist} —{' '}
                              {rel.english_title || rel.title}
                            </div>
                          )}
                          {rel.format && (
                            <div className="muted" style={{ fontSize: 10.5 }}>
                              {rel.format}
                              {rel.country ? ` · ${rel.country}` : ''}
                            </div>
                          )}
                        </div>
                        <button
                          className="btn primary"
                          style={{ fontSize: 11 }}
                          disabled={isPreviewing}
                          onClick={() => void handlePreviewRelease(selectedProposal, rel)}
                        >
                          {isPreviewing ? 'Loading…' : 'Preview & Match'}
                        </button>
                      </div>
                    );
                  })}
                </div>
              )}

              {/* Active Two-Tier Release Enrichment Preview */}
              {activePreview && (
                <div
                  className="diff-box"
                  style={{
                    marginTop: 10,
                    borderColor: 'rgba(46, 196, 182, 0.5)',
                    background: 'rgba(46, 196, 182, 0.08)',
                  }}
                >
                  <div style={{ display: 'flex', gap: 10, alignItems: 'center', marginBottom: 8 }}>
                    {activePreview.release.cover_data_url && (
                      <img
                        src={activePreview.release.cover_data_url}
                        alt="Release cover"
                        style={{
                          width: 56,
                          height: 56,
                          borderRadius: 6,
                          objectFit: 'cover',
                          border: '1px solid rgba(255,255,255,0.15)',
                        }}
                      />
                    )}
                    <div>
                      <div style={{ fontWeight: 700, fontSize: 12.5 }}>
                        {activePreview.release.summary.album_artist} —{' '}
                        {activePreview.release.summary.title} (
                        {activePreview.release.summary.year ?? 'n/a'})
                      </div>
                      {(activePreview.english_title || activePreview.english_artist) && (
                        <div style={{ fontSize: 11.5, color: '#fde68a', fontWeight: 600 }}>
                          EN: {activePreview.english_artist || activePreview.release.summary.album_artist}{' '}
                          — {activePreview.english_title || activePreview.release.summary.title}
                        </div>
                      )}
                      <div className="muted" style={{ fontSize: 11 }}>
                        Matched <strong>{activePreview.matched_track_count}</strong> of{' '}
                        <strong>{activePreview.total_local_tracks}</strong> local tracks ·{' '}
                        {activePreview.release.cover_data_url
                          ? 'Cover Art Ready'
                          : 'No remote cover'}
                      </div>
                      <div className="muted" style={{ fontSize: 10.5 }}>
                        Preserves track-level <strong>Artist</strong> &amp;{' '}
                        <strong>Composer</strong> credits while aligning collection metadata.
                      </div>
                    </div>
                  </div>

                  <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                    {activePreview.align_and_consolidate_operations.length > 0 && (
                      <button
                        className="btn primary"
                        onClick={() => onStage(activePreview.align_and_consolidate_operations)}
                      >
                        Stage {activePreview.release.summary.provider.toUpperCase()} Enrich +
                        Consolidate ({activePreview.align_and_consolidate_operations.length})
                      </button>
                    )}
                    {activePreview.align_and_consolidate_english_operations &&
                      activePreview.align_and_consolidate_english_operations.length > 0 && (
                        <button
                          className="btn"
                          style={{
                            borderColor: 'rgba(253, 230, 138, 0.5)',
                            color: '#fde68a',
                          }}
                          onClick={() =>
                            onStage(activePreview.align_and_consolidate_english_operations!)
                          }
                        >
                          Stage {activePreview.release.summary.provider.toUpperCase()} Enrich +
                          English Title → /{activePreview.english_title || activePreview.release.summary.title}/ (
                          {activePreview.align_and_consolidate_english_operations.length})
                        </button>
                      )}
                    {activePreview.align_tags_only_operations.length > 0 && (
                      <button
                        className="btn"
                        onClick={() => onStage(activePreview.align_tags_only_operations)}
                      >
                        Stage {activePreview.release.summary.provider.toUpperCase()} Tag &amp; Art
                        Enrichment Only ({activePreview.align_tags_only_operations.length})
                      </button>
                    )}
                  </div>
                </div>
              )}
            </div>

            {/* Sample Track Discrepancies */}
            <div>
              <strong style={{ fontSize: 12, display: 'block', marginBottom: 6 }}>
                Track Discrepancies ({selectedProposal.sample_discrepancies.length} shown)
              </strong>
              {selectedProposal.sample_discrepancies.map((d) => (
                <div
                  key={d.path}
                  className="diff-box"
                  style={{
                    display: 'flex',
                    flexDirection: 'column',
                    gap: 4,
                    marginBottom: 6,
                  }}
                >
                  <div style={{ display: 'flex', justifyContent: 'space-between', gap: 6 }}>
                    <strong style={{ fontSize: 11.5 }}>{d.title}</strong>
                    <button
                      className="btn"
                      style={{ fontSize: 10, padding: '2px 6px' }}
                      onClick={() => void revealPathInOs(d.path)}
                    >
                      Reveal
                    </button>
                  </div>
                  <div className="muted" style={{ fontSize: 10, wordBreak: 'break-all' }}>
                    <code>{d.path}</code>
                  </div>
                  <div className="row-gap" style={{ flexWrap: 'wrap', gap: 4 }}>
                    {d.issues.map((iss) => (
                      <span key={iss} className="pill ok" style={{ fontSize: 10 }}>
                        {iss}
                      </span>
                    ))}
                  </div>
                </div>
              ))}
            </div>
          </aside>
        )}
      </div>
    </div>
  );
};
