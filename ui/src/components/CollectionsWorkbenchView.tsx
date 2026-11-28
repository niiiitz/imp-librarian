import React, { useEffect, useMemo, useState } from 'react';
import {
  BatchYearLookupProgress,
  BatchYearMatch,
  CollectionCatalogItem,
  CollectionsCatalogReport,
  CoverArtCandidate,
  fetchBatchYearLookupStatus,
  fetchCollectionsCatalog,
  fetchRemoteCoverImage,
  getApiBaseUrl,
  getCollectionArtUrl,
  revealPathInOs,
  searchMultiSourceCovers,
  stageLocalCoverImage,
  StagedOperationInput,
  startBatchYearLookup,
  stopBatchYearLookup,
} from '../api';

interface CollectionsWorkbenchViewProps {
  onStage: (items: StagedOperationInput[]) => Promise<boolean | void> | void;
  refreshToken?: number;
  onCountsLoaded?: (issuesCount: number) => void;
  initialSearch?: string;
  initialSearchNonce?: number;
}

type CatalogFilter =
  | 'missing'
  | 'mixed'
  | 'partial'
  | 'needs_art'
  | 'missing_year'
  | 'mixed_year'
  | 'all'
  | 'ok';
type CatalogSort = 'tracks_desc' | 'alpha';

function isSoundtrackTitle(title: string): boolean {
  return /soundtrack|\bost\b|gamerip|game rip|original sound|music works|music collection|sound selection/i.test(
    title,
  );
}

function statusPillClass(status: string): string {
  if (status === 'missing') return 'danger';
  if (status === 'mixed' || status === 'partial') return 'warn';
  return 'ok';
}

function statusLabel(c: CollectionCatalogItem): string {
  if (c.art_status === 'missing') return 'No Art';
  if (c.art_status === 'partial') return `${c.missing_art_count} Missing`;
  if (c.art_status === 'mixed') return `${c.distinct_art_count} Covers`;
  return 'Clean';
}

function yearTileLabel(c: CollectionCatalogItem): { text: string; warn: boolean } {
  if (c.year_status === 'ok' && c.release_year) {
    return { text: String(c.release_year), warn: false };
  }
  if (c.year_status === 'mixed') {
    const label =
      c.distinct_years.length > 0 ? c.distinct_years.join('/') : 'Mixed Years';
    return { text: label, warn: true };
  }
  if (c.year_status === 'partial' && c.release_year) {
    return { text: `${c.release_year} (${c.missing_year_count} missing yr)`, warn: true };
  }
  return { text: 'No Year', warn: true };
}

export const CollectionsWorkbenchView: React.FC<CollectionsWorkbenchViewProps> = ({
  onStage,
  refreshToken = 0,
  onCountsLoaded,
  initialSearch,
  initialSearchNonce,
}) => {
  const [apiBaseUrl, setApiBaseUrl] = useState<string>('http://127.0.0.1:18899');
  const [filter, setFilter] = useState<CatalogFilter>('missing');
  const [search, setSearch] = useState('');
  const [sort, setSort] = useState<CatalogSort>('tracks_desc');
  const [offset, setOffset] = useState(0);
  const limit = 120;

  const [report, setReport] = useState<CollectionsCatalogReport | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);

  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [manualYearInput, setManualYearInput] = useState('');

  // Batch Year Lookup panel state
  const [batchPanelOpen, setBatchPanelOpen] = useState(false);
  const [batchLimit, setBatchLimit] = useState<number>(50);
  const [batchYearProgress, setBatchYearProgress] = useState<BatchYearLookupProgress | null>(null);
  const [batchError, setBatchError] = useState<string | null>(null);

  // Multi-source cover search state
  const [lookupQuery, setLookupQuery] = useState('');
  const [searchingCatalog, setSearchingCatalog] = useState(false);
  const [discogsAuthed, setDiscogsAuthed] = useState<boolean | null>(null);
  const [steamgriddbConfigured, setSteamgriddbConfigured] = useState<boolean | null>(null);
  const [providerFilter, setProviderFilter] = useState<
    'all' | 'itunes' | 'deezer' | 'internet_archive' | 'catalog' | 'steamgriddb'
  >('all');
  const [coverCandidates, setCoverCandidates] = useState<CoverArtCandidate[]>([]);
  const [vgmdbSearchUrl, setVgmdbSearchUrl] = useState<string | null>(null);
  const [lookupError, setLookupError] = useState<string | null>(null);
  const [fetchingReleaseId, setFetchingReleaseId] = useState<string | null>(null);

  // Custom / Paste URL / Dropzone cover state
  const [customImageUrl, setCustomImageUrl] = useState('');
  const [loadingCustomUrl, setLoadingCustomUrl] = useState(false);
  const [stagedArtDataUrl, setStagedArtDataUrl] = useState<string | null>(null);
  const [stagedArtMime, setStagedArtMime] = useState<string>('image/jpeg');
  const [stagedArtPath, setStagedArtPath] = useState<string | null>(null);
  const [writeFolderCover, setWriteFolderCover] = useState(false);
  const [drawerNotice, setDrawerNotice] = useState<string | null>(null);

  useEffect(() => {
    void getApiBaseUrl().then(setApiBaseUrl);
  }, []);

  useEffect(() => {
    const q = (initialSearch ?? '').trim();
    if (!q) return;
    setSearch(q);
    setFilter('all');
    setOffset(0);
  }, [initialSearch, initialSearchNonce]);

  useEffect(() => {
    let mounted = true;
    void fetchBatchYearLookupStatus()
      .then((res) => {
        if (mounted && res.ok) {
          setBatchYearProgress(res.progress);
          if (res.progress.active || res.progress.matches.length > 0) {
            setBatchPanelOpen(true);
          }
        }
      })
      .catch(() => {
        // ignore initial status error
      });
    return () => {
      mounted = false;
    };
  }, []);

  useEffect(() => {
    if (!batchYearProgress?.active) return;
    const timer = window.setInterval(async () => {
      try {
        const res = await fetchBatchYearLookupStatus();
        if (res.ok) {
          setBatchYearProgress(res.progress);
        }
      } catch {
        // ignore transient error
      }
    }, 900);
    return () => window.clearInterval(timer);
  }, [batchYearProgress?.active]);

  useEffect(() => {
    setOffset(0);
  }, [filter, search, sort]);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setLoadError(null);
    fetchCollectionsCatalog({ filter, search, sort, limit, offset })
      .then((res) => {
        if (cancelled) return;
        setReport(res.report);
        if (onCountsLoaded) {
          const issues =
            res.report.missing_art_collections +
            res.report.partial_art_collections +
            res.report.mixed_art_collections;
          onCountsLoaded(issues);
        }
      })
      .catch((e) => {
        if (!cancelled) {
          setReport(null);
          setLoadError(e instanceof Error ? e.message : 'Failed to load collections catalog');
        }
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [filter, search, sort, offset, refreshToken, onCountsLoaded]);

  const selectedCollection = useMemo(
    () => report?.collections.find((c) => c.id === selectedId) ?? null,
    [report, selectedId],
  );

  const handleSelectCollection = (c: CollectionCatalogItem) => {
    setSelectedId(c.id);
    setManualYearInput(c.release_year ? String(c.release_year) : '');
    const lowerArt = c.album_artist.trim().toLowerCase();
    const genericArt =
      !lowerArt ||
      lowerArt === 'various artists' ||
      lowerArt === 'unknown artist' ||
      lowerArt === 'soundtracks' ||
      lowerArt === c.album_title.trim().toLowerCase() ||
      isSoundtrackTitle(c.album_title);
    setLookupQuery((genericArt ? c.album_title : `${c.album_artist} ${c.album_title}`).trim());
    setCoverCandidates([]);
    setProviderFilter('all');
    setVgmdbSearchUrl(`https://vgmdb.net/search?q=${encodeURIComponent(c.album_title)}`);
    setLookupError(null);
    setDrawerNotice(null);
    setStagedArtDataUrl(null);
    setStagedArtPath(null);
    setCustomImageUrl('');
  };

  const buildYearStageOps = (
    mount_root: string,
    album_title: string,
    paths: string[],
    year: number,
    oldYearLabel: string,
    sourceLabel: string,
  ): StagedOperationInput[] =>
    paths.map((p) => ({
      kind: 'tag_edit',
      mount_root,
      old_path: p,
      new_path: null,
      tag_patch: { year },
      tag_diffs: [
        {
          field: 'year',
          old_value: oldYearLabel,
          new_value: String(year),
        },
      ],
      old_art_summary: null,
      new_art_summary: null,
      signals: [`Release Year (${sourceLabel}): ${album_title} -> ${year}`],
    }));

  const handleStageYearForCollection = async (
    item: CollectionCatalogItem,
    paths: string[],
    year: number,
    sourceLabel: string,
  ) => {
    if (!Number.isInteger(year) || year < 1900 || year > 2100) {
      setLookupError('Please enter a valid 4-digit release year between 1900 and 2100.');
      return;
    }
    if (paths.length === 0) return;
    setLookupError(null);
    const oldLabel =
      item.distinct_years.length > 0 ? item.distinct_years.join(', ') : '(missing)';
    const ops = buildYearStageOps(
      item.mount_root,
      item.album_title,
      paths,
      year,
      oldLabel,
      sourceLabel,
    );
    const ok = await onStage(ops);
    if (ok !== false) {
      setDrawerNotice(
        `Staged release year ${year} (${sourceLabel}) for ${ops.length} track(s) in "${item.album_title}".`,
      );
    } else {
      setDrawerNotice(null);
      setLookupError('Failed to add release year batch to the Staging Queue.');
    }
  };

  const handleStartBatchYear = async () => {
    setBatchError(null);
    setBatchPanelOpen(true);
    try {
      const res = await startBatchYearLookup({
        max_collections: batchLimit,
        search: search.trim() || undefined,
      });
      if (!res.ok) {
        setBatchError(res.error || 'Failed to start batch year lookup');
      } else {
        setBatchYearProgress(res.progress);
      }
    } catch (e) {
      setBatchError(e instanceof Error ? e.message : 'Failed to start batch year lookup');
    }
  };

  const handleStopBatchYear = async () => {
    try {
      const res = await stopBatchYearLookup();
      if (res.ok) setBatchYearProgress(res.progress);
    } catch {
      // ignore
    }
  };

  const handleStageBatchMatches = async (matches: BatchYearMatch[]) => {
    if (matches.length === 0) return;
    setBatchError(null);
    const ops: StagedOperationInput[] = matches.flatMap((m) =>
      buildYearStageOps(
        m.mount_root,
        m.album_title,
        m.track_paths,
        m.matched_year,
        '(missing)',
        `${m.provider_label} (${Math.round(m.confidence * 100)}%)`,
      ),
    );
    const ok = await onStage(ops);
    if (ok === false) {
      setBatchError('Failed to stage matched release years.');
    }
  };

  const handleSearchCovers = async (item: CollectionCatalogItem) => {
    setSearchingCatalog(true);
    setLookupError(null);
    setCoverCandidates([]);
    setProviderFilter('all');
    const q = lookupQuery.trim() || item.album_title;
    const sameName = item.album_artist.toLowerCase() === item.album_title.toLowerCase();
    const suppressArtist = sameName || isSoundtrackTitle(item.album_title);
    try {
      const res = await searchMultiSourceCovers({
        query: q,
        artist: suppressArtist ? undefined : item.album_artist,
      });
      setDiscogsAuthed(res.result.discogs_authenticated);
      setSteamgriddbConfigured(res.result.steamgriddb_configured);
      setVgmdbSearchUrl(res.result.vgmdb_search_url);
      setCoverCandidates(res.result.candidates);
      if (res.result.candidates.length === 0) {
        setLookupError(
          'No covers matched across iTunes, Deezer, Internet Archive, Discogs, or MusicBrainz. Try simplifying the title, pasting an archive.org/details/... URL, or clicking VGMdb ↗.',
        );
      }
    } catch (e) {
      setLookupError(e instanceof Error ? e.message : 'Cover search failed');
    } finally {
      setSearchingCatalog(false);
    }
  };

  const filteredCandidates = useMemo(() => {
    if (providerFilter === 'all') return coverCandidates;
    if (providerFilter === 'itunes') {
      return coverCandidates.filter((c) => c.provider === 'itunes_us' || c.provider === 'itunes_jp');
    }
    if (providerFilter === 'deezer') {
      return coverCandidates.filter((c) => c.provider === 'deezer');
    }
    if (providerFilter === 'internet_archive') {
      return coverCandidates.filter((c) => c.provider === 'internet_archive');
    }
    if (providerFilter === 'steamgriddb') {
      return coverCandidates.filter((c) => c.provider === 'steamgriddb');
    }
    return coverCandidates.filter((c) => c.provider === 'discogs' || c.provider === 'musicbrainz');
  }, [coverCandidates, providerFilter]);

  const stageCoverDataUrlForTracks = async (
    item: CollectionCatalogItem,
    paths: string[],
    dataUrl: string,
    mime: string,
    sourceLabel: string,
    existingStagedPath?: string | null,
    alsoYear?: number | null,
  ) => {
    setLookupError(null);
    let artPath = existingStagedPath ?? null;
    if (!artPath) {
      const stagedImg = await stageLocalCoverImage(dataUrl, mime);
      if (!stagedImg.ok || !stagedImg.staged_art_path) {
        setLookupError(stagedImg.error || 'Failed to persist staged artwork blob');
        return;
      }
      artPath = stagedImg.staged_art_path;
      setStagedArtPath(artPath);
    }

    const validYear =
      alsoYear != null && Number.isInteger(alsoYear) && alsoYear >= 1900 && alsoYear <= 2100
        ? alsoYear
        : null;

    const ops: StagedOperationInput[] = paths.map((p) => ({
      kind: 'art_embed',
      mount_root: item.mount_root,
      old_path: p,
      new_path: null,
      tag_patch: {
        artwork_file_path: artPath,
        artwork_mime: mime,
        write_folder_cover: writeFolderCover,
        ...(validYear != null ? { year: validYear } : {}),
      },
      tag_diffs:
        validYear != null
          ? [
              {
                field: 'year',
                old_value:
                  item.distinct_years.length > 0 ? item.distinct_years.join(', ') : '(missing)',
                new_value: String(validYear),
              },
            ]
          : [],
      old_art_summary:
        item.art_status === 'missing'
          ? 'No embedded artwork'
          : `${item.distinct_art_count} variant(s)`,
      new_art_summary: `${sourceLabel} (${mime})`,
      signals: [
        validYear != null
          ? `Collection Artwork + Year (${validYear}): ${sourceLabel}`
          : `Collection Artwork Workbench: ${sourceLabel}`,
      ],
    }));
    const ok = await onStage(ops);
    if (ok !== false) {
      setDrawerNotice(
        validYear != null
          ? `Staged cover artwork + year ${validYear} (${sourceLabel}) for ${ops.length} track(s) in "${item.album_title}".`
          : `Staged cover artwork (${sourceLabel}) for ${ops.length} track(s) in "${item.album_title}".`,
      );
    } else {
      setDrawerNotice(null);
      setLookupError('Failed to add cover artwork batch to the Staging Queue.');
    }
  };

  const handleStageRemoteCover = async (
    item: CollectionCatalogItem,
    imageUrl: string,
    label: string,
    releaseKey?: string,
    alsoYear?: number | null,
  ) => {
    setFetchingReleaseId(releaseKey ?? 'custom-url');
    setLookupError(null);
    try {
      const res = await fetchRemoteCoverImage(imageUrl);
      if (!res.ok) {
        setLookupError(res.error || 'Failed to download cover image');
        return;
      }
      setStagedArtDataUrl(res.data_url);
      setStagedArtMime(res.mime);
      setStagedArtPath(res.staged_art_path ?? null);
      await stageCoverDataUrlForTracks(
        item,
        item.track_paths,
        res.data_url,
        res.mime,
        label,
        res.staged_art_path,
        alsoYear,
      );
    } catch (e) {
      setLookupError(e instanceof Error ? e.message : 'Image fetch failed');
    } finally {
      setFetchingReleaseId(null);
    }
  };

  const handleLoadRemotePreviewOnly = async () => {
    const url = customImageUrl.trim();
    if (!url) return;
    setLoadingCustomUrl(true);
    setLookupError(null);
    try {
      const res = await fetchRemoteCoverImage(url);
      if (!res.ok) {
        setLookupError(res.error || 'Failed to load remote image');
        return;
      }
      setStagedArtDataUrl(res.data_url);
      setStagedArtMime(res.mime);
      setStagedArtPath(res.staged_art_path ?? null);
      setDrawerNotice(`Loaded ${Math.round(res.byte_len / 1024)} KB (${res.mime}) preview.`);
    } catch (e) {
      setLookupError(e instanceof Error ? e.message : 'Failed to load remote image');
    } finally {
      setLoadingCustomUrl(false);
    }
  };

  const handleStageUnifyFromDonor = async (
    item: CollectionCatalogItem,
    donorPath: string,
    targetPaths: string[],
    summaryLabel: string,
  ) => {
    const ops: StagedOperationInput[] = targetPaths
      .filter((p) => p !== donorPath)
      .map((p) => ({
        kind: 'art_embed',
        mount_root: item.mount_root,
        old_path: p,
        new_path: null,
        tag_patch: {
          copy_artwork_from_path: donorPath,
          write_folder_cover: writeFolderCover,
        },
        tag_diffs: [],
        old_art_summary: 'Outlier or missing cover art',
        new_art_summary: summaryLabel,
        signals: [`Collection Artwork Unify: ${summaryLabel}`],
      }));
    if (ops.length === 0) return;
    const ok = await onStage(ops);
    if (ok !== false) {
      setDrawerNotice(
        `Staged artwork unification for ${ops.length} track(s) in "${item.album_title}".`,
      );
    } else {
      setDrawerNotice(null);
      setLookupError('Failed to add artwork unification batch to the Staging Queue.');
    }
  };

  const handleLocalFilePicked = (file: File | null | undefined) => {
    if (!file) return;
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === 'string') {
        setStagedArtDataUrl(reader.result);
        setStagedArtMime(file.type || 'image/jpeg');
        setStagedArtPath(null);
        setDrawerNotice(`Loaded local image "${file.name}". Ready to stage.`);
      }
    };
    reader.readAsDataURL(file);
  };

  const collections = report?.collections ?? [];
  const filteredTotal = report?.filtered_total ?? 0;

  return (
    <div>
      {/* Header Banner */}
      <div
        className="card"
        style={{
          borderColor: 'rgba(46, 196, 182, 0.35)',
          background: 'linear-gradient(135deg, rgba(46, 196, 182, 0.08), var(--bg-card))',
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
          <div>
            <div className="row-gap" style={{ marginBottom: 4, flexWrap: 'wrap' }}>
              <h2 style={{ margin: 0, fontSize: 16 }}>
                Collections, Artwork &amp; Year Workbench ({report?.total_collections ?? 0} folders)
              </h2>
              {report && (
                <span
                  className={`pill ${report.missing_year_collections === 0 ? 'ok' : 'warn'}`}
                  title="Albums with a consistent embedded release year across all tracks"
                >
                  Years: {report.ok_year_collections}/{report.total_collections} tagged
                </span>
              )}
              {report && report.png_time_false_positives_filtered > 0 && (
                <span
                  className="pill ok"
                  title="Albums whose embedded PNG covers have identical pixel data and differed only by encoder tIME timestamps"
                >
                  Filtered {report.png_time_false_positives_filtered} PNG timestamp duplicates
                </span>
              )}
            </div>
            <p className="muted" style={{ margin: 0, fontSize: 12 }}>
              Browse your library as album collections instead of a flat track list. Fix albums
              missing art or release year, unify outlier tracks, or stage artwork &amp; dates from
              iTunes, Deezer, Discogs, MusicBrainz, URL, or drag-and-drop.
            </p>
          </div>
          <div className="row-gap">
            <input
              className="input"
              style={{ width: 230 }}
              placeholder="Search album, artist, or folder…"
              value={search}
              onChange={(e) => setSearch(e.target.value)}
            />
            <select
              className="input"
              value={sort}
              onChange={(e) => setSort(e.target.value as CatalogSort)}
            >
              <option value="tracks_desc">Sort: Most Tracks</option>
              <option value="alpha">Sort: Album A–Z</option>
            </select>
            <button
              className={`btn ${batchPanelOpen ? 'primary' : ''}`}
              onClick={() => setBatchPanelOpen((v) => !v)}
            >
              {batchPanelOpen ? 'Hide Year Lookup' : 'Batch Lookup Missing Years'}
            </button>
          </div>
        </div>

        {/* Filter Pills */}
        <div className="row-gap" style={{ marginTop: 12, flexWrap: 'wrap', gap: 6 }}>
          <button
            className={`btn ${filter === 'missing' ? 'primary' : ''}`}
            onClick={() => setFilter('missing')}
          >
            Missing Art ({report?.missing_art_collections ?? 0})
          </button>
          <button
            className={`btn ${filter === 'mixed' ? 'primary' : ''}`}
            onClick={() => setFilter('mixed')}
          >
            Mixed Art ({report?.mixed_art_collections ?? 0})
          </button>
          <button
            className={`btn ${filter === 'partial' ? 'primary' : ''}`}
            onClick={() => setFilter('partial')}
          >
            Partial Art ({report?.partial_art_collections ?? 0})
          </button>
          <button
            className={`btn ${filter === 'needs_art' ? 'primary' : ''}`}
            onClick={() => setFilter('needs_art')}
          >
            All Needing Art (
            {(report?.missing_art_collections ?? 0) +
              (report?.mixed_art_collections ?? 0) +
              (report?.partial_art_collections ?? 0)}
            )
          </button>
          <button
            className={`btn ${filter === 'missing_year' ? 'primary' : ''}`}
            onClick={() => setFilter('missing_year')}
          >
            Missing Year ({report?.missing_year_collections ?? 0})
          </button>
          <button
            className={`btn ${filter === 'mixed_year' ? 'primary' : ''}`}
            onClick={() => setFilter('mixed_year')}
          >
            Partial / Mixed Year (
            {(report?.partial_year_collections ?? 0) + (report?.mixed_year_collections ?? 0)})
          </button>
          <button
            className={`btn ${filter === 'all' ? 'primary' : ''}`}
            onClick={() => setFilter('all')}
          >
            All Collections ({report?.total_collections ?? 0})
          </button>
          <button
            className={`btn ${filter === 'ok' ? 'primary' : ''}`}
            onClick={() => setFilter('ok')}
          >
            Clean Art ({report?.ok_collections ?? 0})
          </button>
        </div>

        {batchPanelOpen && (
          <div
            style={{
              marginTop: 12,
              paddingTop: 12,
              borderTop: '1px solid rgba(255,255,255,0.08)',
            }}
          >
            <div
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                alignItems: 'center',
                gap: 8,
                flexWrap: 'wrap',
              }}
            >
              <div>
                <strong style={{ fontSize: 13 }}>Batch Lookup Missing Release Years</strong>
                <div className="muted" style={{ fontSize: 11.5 }}>
                  Queries iTunes (US/JP) &amp; Discogs/MusicBrainz for albums missing a release year
                  (honoring your current search box) and previews matches before staging.
                </div>
              </div>
              <div className="row-gap">
                <select
                  className="input"
                  value={batchLimit}
                  onChange={(e) => setBatchLimit(Number(e.target.value))}
                  disabled={batchYearProgress?.active}
                >
                  <option value={25}>Top 25 missing-year albums</option>
                  <option value={50}>Top 50 missing-year albums</option>
                  <option value={100}>Top 100 missing-year albums</option>
                </select>
                {batchYearProgress?.active ? (
                  <button className="btn" onClick={() => void handleStopBatchYear()}>
                    Stop ({batchYearProgress.processed_collections}/{batchYearProgress.total_collections})
                  </button>
                ) : (
                  <button className="btn primary" onClick={() => void handleStartBatchYear()}>
                    Start Batch Year Lookup
                  </button>
                )}
              </div>
            </div>

            {batchError && (
              <div className="diff-box" style={{ color: '#fda4af', marginTop: 8 }}>
                {batchError}
              </div>
            )}

            {batchYearProgress &&
              (batchYearProgress.active ||
                batchYearProgress.processed_collections > 0 ||
                batchYearProgress.matches.length > 0) && (
                <div style={{ marginTop: 10 }}>
                  <div
                    style={{
                      display: 'flex',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      fontSize: 11.5,
                      marginBottom: 6,
                      gap: 8,
                      flexWrap: 'wrap',
                    }}
                  >
                    <span>{batchYearProgress.message}</span>
                    {batchYearProgress.high_confidence_count > 0 && (
                      <button
                        className="btn primary"
                        style={{ fontSize: 11.5 }}
                        onClick={() =>
                          void handleStageBatchMatches(
                            batchYearProgress.matches.filter((m) => m.high_confidence),
                          )
                        }
                      >
                        Stage All High-Confidence ({batchYearProgress.high_confidence_count})
                      </button>
                    )}
                  </div>

                  {batchYearProgress.matches.length > 0 && (
                    <div
                      style={{
                        maxHeight: 230,
                        overflowY: 'auto',
                        border: '1px solid var(--border)',
                        borderRadius: 6,
                        background: '#11141c',
                      }}
                    >
                      <table style={{ width: '100%', borderCollapse: 'collapse', fontSize: 11.5 }}>
                        <thead>
                          <tr style={{ textAlign: 'left', borderBottom: '1px solid var(--border)' }}>
                            <th style={{ padding: '6px 8px' }}>Album</th>
                            <th style={{ padding: '6px 8px' }}>Artist</th>
                            <th style={{ padding: '6px 8px' }}>Tracks</th>
                            <th style={{ padding: '6px 8px' }}>Year</th>
                            <th style={{ padding: '6px 8px' }}>Source</th>
                            <th style={{ padding: '6px 8px' }}>Confidence</th>
                            <th style={{ padding: '6px 8px' }}>Action</th>
                          </tr>
                        </thead>
                        <tbody>
                          {batchYearProgress.matches.map((m) => (
                            <tr
                              key={m.collection_id}
                              style={{ borderBottom: '1px solid rgba(255,255,255,0.05)' }}
                            >
                              <td style={{ padding: '5px 8px' }} title={m.matched_title}>
                                {m.album_title}
                              </td>
                              <td style={{ padding: '5px 8px' }} className="muted">
                                {m.album_artist}
                              </td>
                              <td style={{ padding: '5px 8px' }}>{m.track_count}</td>
                              <td style={{ padding: '5px 8px', fontWeight: 700, color: 'var(--accent)' }}>
                                {m.matched_year}
                              </td>
                              <td style={{ padding: '5px 8px' }}>{m.provider_label}</td>
                              <td style={{ padding: '5px 8px' }}>
                                <span
                                  className={`pill ${m.high_confidence ? 'ok' : 'warn'}`}
                                  style={{ fontSize: 10, padding: '1px 6px' }}
                                >
                                  {Math.round(m.confidence * 100)}%
                                </span>
                              </td>
                              <td style={{ padding: '5px 8px' }}>
                                <button
                                  className="btn"
                                  style={{ fontSize: 10.5, padding: '2px 8px' }}
                                  onClick={() => void handleStageBatchMatches([m])}
                                >
                                  Stage Year
                                </button>
                              </td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  )}
                </div>
              )}
          </div>
        )}
      </div>

      {loadError && (
        <div className="card" style={{ borderColor: 'var(--danger)', color: '#fda4af' }}>
          {loadError}
        </div>
      )}

      {/* Main Grid + Right Artwork Drawer */}
      <div
        style={{
          display: 'grid',
          gridTemplateColumns: selectedCollection ? '1fr 420px' : '1fr',
          gap: 16,
          alignItems: 'start',
        }}
      >
        <div>
          {loading ? (
            <div className="card muted">Scanning cached library collections &amp; artwork…</div>
          ) : collections.length === 0 ? (
            <div className="card muted">
              No collections match the current filter. Try switching filters or clearing the search
              query.
            </div>
          ) : (
            <>
              <div
                style={{
                  display: 'grid',
                  gridTemplateColumns: 'repeat(auto-fill, minmax(175px, 1fr))',
                  gap: 12,
                }}
              >
                {collections.map((c) => {
                  const isSelected = c.id === selectedId;
                  const coverSrc = getCollectionArtUrl(
                    apiBaseUrl,
                    c.majority_art_hash,
                    c.majority_sample_path,
                  );
                  return (
                    <div
                      key={c.id}
                      className="card"
                      onClick={() => handleSelectCollection(c)}
                      style={{
                        margin: 0,
                        padding: 10,
                        cursor: 'pointer',
                        borderColor: isSelected ? 'var(--accent)' : undefined,
                        background: isSelected ? 'rgba(46, 196, 182, 0.11)' : 'var(--bg-card)',
                        display: 'flex',
                        flexDirection: 'column',
                        gap: 8,
                      }}
                    >
                      <div
                        style={{
                          position: 'relative',
                          width: '100%',
                          aspectRatio: '1 / 1',
                          borderRadius: 6,
                          overflow: 'hidden',
                          background: '#10131a',
                          border: '1px solid var(--border)',
                          display: 'flex',
                          alignItems: 'center',
                          justifyContent: 'center',
                        }}
                      >
                        {coverSrc ? (
                          <img
                            src={coverSrc}
                            alt={c.album_title}
                            loading="lazy"
                            style={{ width: '100%', height: '100%', objectFit: 'cover' }}
                          />
                        ) : (
                          <span className="muted" style={{ fontSize: 28, opacity: 0.45 }}>
                            ◎
                          </span>
                        )}
                        <span
                          className={`pill ${statusPillClass(c.art_status)}`}
                          style={{
                            position: 'absolute',
                            top: 6,
                            left: 6,
                            fontSize: 10,
                            padding: '2px 7px',
                            background: 'rgba(17, 19, 24, 0.86)',
                          }}
                        >
                          {statusLabel(c)}
                        </span>
                        {c.codecs.length > 0 && (
                          <span
                            className="pill"
                            style={{
                              position: 'absolute',
                              bottom: 6,
                              right: 6,
                              fontSize: 9.5,
                              padding: '1px 6px',
                              background: 'rgba(17, 19, 24, 0.86)',
                            }}
                          >
                            {c.codecs.join('+')}
                          </span>
                        )}
                      </div>

                      <div style={{ minWidth: 0 }}>
                        <div
                          style={{
                            fontWeight: 700,
                            fontSize: 12.5,
                            lineHeight: 1.25,
                            whiteSpace: 'nowrap',
                            overflow: 'hidden',
                            textOverflow: 'ellipsis',
                          }}
                          title={c.album_title}
                        >
                          {c.album_title}
                        </div>
                        <div
                          className="muted"
                          style={{
                            fontSize: 11,
                            whiteSpace: 'nowrap',
                            overflow: 'hidden',
                            textOverflow: 'ellipsis',
                          }}
                          title={c.album_artist}
                        >
                          {c.album_artist}
                        </div>
                        <div className="muted" style={{ fontSize: 10.5, marginTop: 2 }}>
                          {c.track_count} tracks ·{' '}
                          {(() => {
                            const yl = yearTileLabel(c);
                            return (
                              <span style={yl.warn ? { color: '#fbbf24' } : undefined}>
                                {yl.text}
                              </span>
                            );
                          })()}
                        </div>
                      </div>
                    </div>
                  );
                })}
              </div>

              {/* Pagination Footer */}
              {filteredTotal > limit && (
                <div
                  className="row-gap"
                  style={{ justifyContent: 'space-between', marginTop: 14, padding: '4px 2px' }}
                >
                  <span className="muted" style={{ fontSize: 11.5 }}>
                    Showing {offset + 1}–{Math.min(offset + collections.length, filteredTotal)} of{' '}
                    {filteredTotal} collections
                  </span>
                  <div className="row-gap">
                    <button
                      className="btn"
                      disabled={offset === 0}
                      onClick={() => setOffset((o) => Math.max(0, o - limit))}
                    >
                      Prev
                    </button>
                    <button
                      className="btn"
                      disabled={offset + limit >= filteredTotal}
                      onClick={() => setOffset((o) => o + limit)}
                    >
                      Next
                    </button>
                  </div>
                </div>
              )}
            </>
          )}
        </div>

        {/* Sticky Right-Hand Artwork Action Drawer */}
        {selectedCollection && (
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
                marginBottom: 8,
              }}
            >
              <div style={{ minWidth: 0 }}>
                <span className={`pill ${statusPillClass(selectedCollection.art_status)}`}>
                  {statusLabel(selectedCollection)}
                </span>
                <h3 style={{ margin: '6px 0 2px', fontSize: 15, wordBreak: 'break-word' }}>
                  {selectedCollection.album_title}
                </h3>
                <div style={{ fontSize: 12, color: 'var(--accent)', fontWeight: 600 }}>
                  {selectedCollection.album_artist}
                  {selectedCollection.release_year ? ` · ${selectedCollection.release_year}` : ''}
                </div>
                <div
                  className="muted"
                  style={{ fontSize: 11, marginTop: 2, wordBreak: 'break-all' }}
                >
                  {selectedCollection.relative_dir} ({selectedCollection.track_count} tracks)
                </div>
              </div>
              <button className="btn" onClick={() => setSelectedId(null)}>
                Close
              </button>
            </div>

            <div className="row-gap" style={{ marginBottom: 12 }}>
              <button
                className="btn"
                onClick={() => void revealPathInOs(selectedCollection.dir_path)}
              >
                Reveal Folder in Finder
              </button>
              <label
                className="row-gap muted"
                style={{ fontSize: 11, cursor: 'pointer', gap: 5 }}
              >
                <input
                  type="checkbox"
                  checked={writeFolderCover}
                  onChange={(e) => setWriteFolderCover(e.target.checked)}
                />
                Also write cover.jpg/png in folder
              </label>
            </div>

            {drawerNotice && (
              <div
                className="diff-box"
                style={{
                  marginBottom: 10,
                  color: '#86efac',
                  borderColor: 'rgba(34, 197, 94, 0.4)',
                }}
              >
                {drawerNotice}
              </div>
            )}

            {/* Section Y: Release Year Metadata */}
            <div
              style={{
                marginBottom: 14,
                paddingBottom: 12,
                borderBottom: '1px solid rgba(255,255,255,0.08)',
              }}
            >
              <div
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                  marginBottom: 6,
                  gap: 6,
                  flexWrap: 'wrap',
                }}
              >
                <strong style={{ fontSize: 12.5 }}>Release Year</strong>
                <span
                  className={`pill ${statusPillClass(selectedCollection.year_status)}`}
                  style={{ fontSize: 10 }}
                >
                  {selectedCollection.year_status === 'ok' && selectedCollection.release_year
                    ? `${selectedCollection.release_year} (all ${selectedCollection.track_count} tracks)`
                    : selectedCollection.year_status === 'missing'
                      ? 'No release year'
                      : `${selectedCollection.distinct_years.join(', ') || 'Partial'} (${selectedCollection.missing_year_count} missing)`}
                </span>
              </div>

              {selectedCollection.year_outlier_track_paths.length > 0 &&
                selectedCollection.release_year != null && (
                  <button
                    className="btn primary"
                    style={{ width: '100%', marginBottom: 8 }}
                    onClick={() =>
                      void handleStageYearForCollection(
                        selectedCollection,
                        selectedCollection.year_outlier_track_paths,
                        selectedCollection.release_year!,
                        'Unify to majority year',
                      )
                    }
                  >
                    Unify {selectedCollection.year_outlier_track_paths.length} Missing/Outlier
                    Track(s) to {selectedCollection.release_year}
                  </button>
                )}

              <div className="row-gap">
                <input
                  className="input"
                  type="number"
                  min={1900}
                  max={2100}
                  style={{ width: 105 }}
                  placeholder="YYYY"
                  value={manualYearInput}
                  onChange={(e) => setManualYearInput(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      void handleStageYearForCollection(
                        selectedCollection,
                        selectedCollection.track_paths,
                        Number(manualYearInput.trim()),
                        'Manual Year',
                      );
                    }
                  }}
                />
                <button
                  className="btn"
                  style={{ flex: 1 }}
                  onClick={() =>
                    void handleStageYearForCollection(
                      selectedCollection,
                      selectedCollection.track_paths,
                      Number(manualYearInput.trim()),
                      'Manual Year',
                    )
                  }
                >
                  Stage Year (All {selectedCollection.track_count} Tracks)
                </button>
              </div>
            </div>

            {/* Section A: Existing Cover Variants & Majority Unifier */}
            {selectedCollection.art_variants.length > 0 && (
              <div
                style={{
                  marginBottom: 14,
                  paddingBottom: 12,
                  borderBottom: '1px solid rgba(255,255,255,0.08)',
                }}
              >
                <strong style={{ display: 'block', fontSize: 12.5, marginBottom: 8 }}>
                  Embedded Cover Variants ({selectedCollection.art_variants.length})
                </strong>

                {selectedCollection.outlier_track_paths.length > 0 &&
                  selectedCollection.majority_sample_path && (
                    <button
                      className="btn primary"
                      style={{ width: '100%', marginBottom: 10 }}
                      onClick={() =>
                        handleStageUnifyFromDonor(
                          selectedCollection,
                          selectedCollection.majority_sample_path!,
                          selectedCollection.outlier_track_paths,
                          'Unified to majority collection cover',
                        )
                      }
                    >
                      Unify {selectedCollection.outlier_track_paths.length} Outlier / Missing
                      Track(s) to Majority Cover
                    </button>
                  )}

                <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                  {selectedCollection.art_variants.map((v) => {
                    const thumb = getCollectionArtUrl(
                      apiBaseUrl,
                      v.raw_hash,
                      v.sample_track_path,
                    );
                    return (
                      <div
                        key={v.canonical_hash}
                        style={{
                          display: 'flex',
                          gap: 10,
                          alignItems: 'center',
                          padding: 8,
                          borderRadius: 6,
                          background: '#13161e',
                          border: v.is_majority
                            ? '1px solid rgba(46, 196, 182, 0.45)'
                            : '1px solid var(--border)',
                        }}
                      >
                        {thumb ? (
                          <img
                            src={thumb}
                            alt={v.sample_track_title}
                            className="art-thumb"
                            style={{ width: 56, height: 56, flexShrink: 0 }}
                          />
                        ) : (
                          <div className="art-thumb" style={{ width: 56, height: 56 }}>
                            N/A
                          </div>
                        )}
                        <div style={{ flex: 1, minWidth: 0 }}>
                          <div className="row-gap" style={{ gap: 6, marginBottom: 2 }}>
                            <span
                              className={`pill ${v.is_majority ? 'ok' : 'warn'}`}
                              style={{ fontSize: 10 }}
                            >
                              {v.is_majority ? 'Majority' : 'Outlier'} · {v.track_count} track(s)
                            </span>
                          </div>
                          <div
                            className="muted"
                            style={{
                              fontSize: 11,
                              whiteSpace: 'nowrap',
                              overflow: 'hidden',
                              textOverflow: 'ellipsis',
                            }}
                          >
                            Sample: {v.sample_track_title}
                          </div>
                          {!v.is_majority && (
                            <button
                              className="btn"
                              style={{ fontSize: 10.5, padding: '3px 8px', marginTop: 4 }}
                              onClick={() =>
                                handleStageUnifyFromDonor(
                                  selectedCollection,
                                  v.sample_track_path,
                                  selectedCollection.track_paths,
                                  `Replaced all tracks from "${v.sample_track_title}"`,
                                )
                              }
                            >
                              Use This Cover for All {selectedCollection.track_count} Tracks
                            </button>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </div>
            )}

            {/* Section B: Multi-Source Cover Search */}
            <div
              style={{
                marginBottom: 14,
                paddingBottom: 12,
                borderBottom: '1px solid rgba(255,255,255,0.08)',
              }}
            >
              <div
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                  marginBottom: 6,
                  gap: 6,
                  flexWrap: 'wrap',
                }}
              >
                <strong style={{ fontSize: 12.5 }}>
                  Find Cover Art &amp; Release Year (iTunes · Deezer · Archive.org · Discogs · MB · SteamGridDB)
                </strong>
                {discogsAuthed !== null && (
                  <span
                    className={`pill ${discogsAuthed ? 'ok' : 'warn'}`}
                    style={{ fontSize: 10 }}
                  >
                    {discogsAuthed ? 'Discogs + MB' : 'MB Only'}
                  </span>
                )}
              </div>

              <div className="row-gap" style={{ marginBottom: 8 }}>
                <input
                  className="input"
                  style={{ flex: 1 }}
                  value={lookupQuery}
                  onChange={(e) => setLookupQuery(e.target.value)}
                  placeholder="Album title, game name, or Discogs / Archive.org URL…"
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') void handleSearchCovers(selectedCollection);
                  }}
                />
                <button
                  className="btn primary"
                  disabled={searchingCatalog}
                  onClick={() => void handleSearchCovers(selectedCollection)}
                >
                  {searchingCatalog ? 'Searching…' : 'Search'}
                </button>
                <a
                  className="btn"
                  href={
                    vgmdbSearchUrl ??
                    `https://vgmdb.net/search?q=${encodeURIComponent(
                      lookupQuery.trim() || selectedCollection.album_title,
                    )}`
                  }
                  target="_blank"
                  rel="noreferrer"
                  title="Open VGMdb search in browser — copy image URL or drag & drop below"
                  style={{ textDecoration: 'none' }}
                >
                  VGMdb ↗
                </a>
              </div>

              {steamgriddbConfigured === false && (
                <div className="muted" style={{ fontSize: 10.5, marginBottom: 8 }}>
                  Tip: Add a free SteamGridDB API key in <strong>API Keys</strong> for game rip
                  square icons &amp; grids.
                </div>
              )}

              {lookupError && (
                <div className="diff-box" style={{ color: '#fda4af', marginBottom: 8 }}>
                  {lookupError}
                </div>
              )}

              {coverCandidates.length > 0 && (
                <>
                  <div className="row-gap" style={{ marginBottom: 8, flexWrap: 'wrap', gap: 4 }}>
                    {(
                      [
                        ['all', `All (${coverCandidates.length})`],
                        [
                          'itunes',
                          `iTunes (${coverCandidates.filter((c) => c.provider === 'itunes_us' || c.provider === 'itunes_jp').length})`,
                        ],
                        [
                          'deezer',
                          `Deezer (${coverCandidates.filter((c) => c.provider === 'deezer').length})`,
                        ],
                        [
                          'internet_archive',
                          `Archive.org (${coverCandidates.filter((c) => c.provider === 'internet_archive').length})`,
                        ],
                        [
                          'catalog',
                          `Discogs/MB (${coverCandidates.filter((c) => c.provider === 'discogs' || c.provider === 'musicbrainz').length})`,
                        ],
                        [
                          'steamgriddb',
                          `SteamGridDB (${coverCandidates.filter((c) => c.provider === 'steamgriddb').length})`,
                        ],
                      ] as const
                    ).map(([key, label]) => (
                      <button
                        key={key}
                        className={`btn ${providerFilter === key ? 'primary' : ''}`}
                        style={{ fontSize: 10, padding: '2px 7px' }}
                        onClick={() => setProviderFilter(key)}
                      >
                        {label}
                      </button>
                    ))}
                  </div>

                  <div
                    style={{
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 8,
                      maxHeight: 300,
                      overflowY: 'auto',
                    }}
                  >
                    {filteredCandidates.map((r) => {
                      const key = `${r.provider}:${r.id}`;
                      const busy = fetchingReleaseId === key;
                      return (
                        <div
                          key={key}
                          style={{
                            display: 'flex',
                            gap: 8,
                            alignItems: 'center',
                            padding: 7,
                            borderRadius: 6,
                            background: '#13161e',
                            border: '1px solid var(--border)',
                          }}
                        >
                          <img
                            src={r.thumb_url || r.cover_url}
                            alt={r.title}
                            className="art-thumb"
                            style={{ width: 52, height: 52, flexShrink: 0 }}
                          />
                          <div style={{ flex: 1, minWidth: 0 }}>
                            <div
                              style={{
                                fontWeight: 600,
                                fontSize: 12,
                                whiteSpace: 'nowrap',
                                overflow: 'hidden',
                                textOverflow: 'ellipsis',
                              }}
                              title={r.title}
                            >
                              {r.title}
                            </div>
                            <div
                              className="row-gap"
                              style={{ gap: 4, flexWrap: 'wrap', marginTop: 2, marginBottom: 4 }}
                            >
                              <span className="pill accent" style={{ fontSize: 9.5, padding: '1px 6px' }}>
                                {r.provider_label}
                              </span>
                              {r.resolution_hint && (
                                <span className="pill" style={{ fontSize: 9.5, padding: '1px 6px' }}>
                                  {r.resolution_hint}
                                </span>
                              )}
                              <span className="muted" style={{ fontSize: 10.5 }}>
                                {r.artist}
                                {r.year ? ` · ${r.year}` : ''}
                              </span>
                              {r.web_url && (
                                <a
                                  href={r.web_url}
                                  target="_blank"
                                  rel="noreferrer"
                                  title="Open release page"
                                  style={{
                                    fontSize: 10.5,
                                    color: 'var(--accent)',
                                    textDecoration: 'none',
                                  }}
                                >
                                  ↗
                                </a>
                              )}
                            </div>
                            <div className="row-gap" style={{ flexWrap: 'wrap', gap: 5 }}>
                              <button
                                className="btn primary"
                                style={{ fontSize: 10.5, padding: '3px 8px' }}
                                disabled={busy}
                                onClick={() =>
                                  void handleStageRemoteCover(
                                    selectedCollection,
                                    r.cover_url,
                                    `${r.provider_label} (${r.title})`,
                                    key,
                                  )
                                }
                              >
                                {busy
                                  ? 'Downloading…'
                                  : `Stage Cover (All ${selectedCollection.track_count} Tracks)`}
                              </button>
                              {r.year != null && (
                                <button
                                  className="btn"
                                  style={{ fontSize: 10.5, padding: '3px 8px' }}
                                  onClick={() =>
                                    void handleStageYearForCollection(
                                      selectedCollection,
                                      selectedCollection.track_paths,
                                      r.year!,
                                      r.provider_label,
                                    )
                                  }
                                >
                                  Stage Year ({r.year})
                                </button>
                              )}
                              {r.year != null && selectedCollection.year_status === 'missing' && (
                                <button
                                  className="btn"
                                  style={{ fontSize: 10.5, padding: '3px 8px' }}
                                  disabled={busy}
                                  onClick={() =>
                                    void handleStageRemoteCover(
                                      selectedCollection,
                                      r.cover_url,
                                      `${r.provider_label} (${r.title})`,
                                      key,
                                      r.year,
                                    )
                                  }
                                >
                                  Stage Cover + {r.year}
                                </button>
                              )}
                            </div>
                          </div>
                        </div>
                      );
                    })}
                  </div>
                </>
              )}
            </div>

            {/* Section C: Local Image Drop / Picker / Paste URL */}
            <div>
              <strong style={{ display: 'block', fontSize: 12.5, marginBottom: 6 }}>
                Custom Image (File Drop or URL)
              </strong>

              <div
                onDragOver={(e) => e.preventDefault()}
                onDrop={(e) => {
                  e.preventDefault();
                  handleLocalFilePicked(e.dataTransfer.files?.[0]);
                }}
                style={{
                  border: '1px dashed #3c465d',
                  borderRadius: 6,
                  padding: '10px 12px',
                  textAlign: 'center',
                  marginBottom: 8,
                  background: '#12151c',
                }}
              >
                <div className="muted" style={{ fontSize: 11, marginBottom: 6 }}>
                  Drag &amp; drop a PNG / JPG / WebP image here, or pick a file:
                </div>
                <input
                  type="file"
                  accept="image/*"
                  style={{ fontSize: 11 }}
                  onChange={(e) => handleLocalFilePicked(e.target.files?.[0])}
                />
              </div>

              <div className="row-gap" style={{ marginBottom: 8 }}>
                <input
                  className="input"
                  style={{ flex: 1 }}
                  placeholder="Paste direct image URL (https://…)"
                  value={customImageUrl}
                  onChange={(e) => setCustomImageUrl(e.target.value)}
                />
                <button
                  className="btn"
                  disabled={loadingCustomUrl || !customImageUrl.trim()}
                  onClick={() => void handleLoadRemotePreviewOnly()}
                >
                  {loadingCustomUrl ? 'Loading…' : 'Load URL'}
                </button>
              </div>

              {stagedArtDataUrl && (
                <div
                  style={{
                    display: 'flex',
                    alignItems: 'center',
                    gap: 10,
                    padding: 8,
                    borderRadius: 6,
                    background: '#13161e',
                    border: '1px solid rgba(46, 196, 182, 0.45)',
                  }}
                >
                  <img
                    src={stagedArtDataUrl}
                    alt="Staged cover preview"
                    className="art-thumb"
                    style={{ width: 64, height: 64 }}
                  />
                  <div style={{ flex: 1 }}>
                    <div className="muted" style={{ fontSize: 11, marginBottom: 4 }}>
                      Ready ({stagedArtMime})
                    </div>
                    <button
                      className="btn primary"
                      style={{ width: '100%' }}
                      onClick={() =>
                        void stageCoverDataUrlForTracks(
                          selectedCollection,
                          selectedCollection.track_paths,
                          stagedArtDataUrl,
                          stagedArtMime,
                          'Custom Image',
                          stagedArtPath,
                        )
                      }
                    >
                      Stage Custom Cover for All {selectedCollection.track_count} Tracks
                    </button>
                  </div>
                </div>
              )}
            </div>
          </aside>
        )}
      </div>
    </div>
  );
};
