import React, { useEffect, useMemo, useState } from 'react';
import {
  BatchIdentifyProgress,
  BatchTrackIdentityItem,
  fetchBatchIdentifyStatus,
  fetchInventory,
  fetchTrackTags,
  getTrackAudioStreamUrl,
  IdentityReleaseCandidate,
  identifyTrack,
  LocalTrackRecord,
  revealPathInOs,
  resolveTrackByPath,
  StagedOperationInput,
  startBatchIdentify,
  stopBatchIdentify,
  TagFieldDiff,
  TagPatch,
  TrackIdentityReport,
  TrackTagSnapshot,
} from '../api';

interface LibraryEditorViewProps {
  onStage: (items: StagedOperationInput[]) => void;
  focusedTrack?: { track: LocalTrackRecord; nonce: number } | null;
}

export const LibraryEditorView: React.FC<LibraryEditorViewProps> = ({ onStage, focusedTrack }) => {
  const [search, setSearch] = useState('');
  const [tracks, setTracks] = useState<LocalTrackRecord[]>([]);
  const [total, setTotal] = useState(0);
  const [offset, setOffset] = useState(0);
  const [loading, setLoading] = useState(false);

  const [selectedPaths, setSelectedPaths] = useState<Record<string, boolean>>({});
  const [inspectedTrack, setInspectedTrack] = useState<LocalTrackRecord | null>(null);
  const [activeTagSnap, setActiveTagSnap] = useState<TrackTagSnapshot | null>(null);
  const [loadingTags, setLoadingTags] = useState(false);

  const [identifying, setIdentifying] = useState(false);
  const [resolvingPath, setResolvingPath] = useState(false);
  const [identityReport, setIdentityReport] = useState<TrackIdentityReport | null>(null);
  const [identityError, setIdentityError] = useState<string | null>(null);
  const [audioPreviewUrl, setAudioPreviewUrl] = useState<string | null>(null);
  const [audioPreviewPath, setAudioPreviewPath] = useState<string | null>(null);

  // Batch Chromaprint / AcoustID state
  const [batchProgress, setBatchProgress] = useState<BatchIdentifyProgress | null>(null);
  const [unlabeledCount, setUnlabeledCount] = useState<number>(0);
  const [unmatchedCount, setUnmatchedCount] = useState<number>(0);
  const [batchFetchIsrc, setBatchFetchIsrc] = useState<boolean>(false);
  const [batchForceRefresh, setBatchForceRefresh] = useState<boolean>(false);
  const [batchFilter, setBatchFilter] = useState<'all' | 'matched' | 'unmatched'>('matched');
  const [batchSearch, setBatchSearch] = useState<string>('');
  const [chosenCandidateIdx, setChosenCandidateIdx] = useState<Record<string, number>>({});
  const [showBatchPanel, setShowBatchPanel] = useState<boolean>(false);

  // Single / manual edit form fields
  const [title, setTitle] = useState('');
  const [artist, setArtist] = useState('');
  const [album, setAlbum] = useState('');
  const [albumArtist, setAlbumArtist] = useState('');
  const [year, setYear] = useState('');
  const [genre, setGenre] = useState('');
  const [isrc, setIsrc] = useState('');
  const [newArtDataUrl, setNewArtDataUrl] = useState<string | null>(null);
  const [newArtMime, setNewArtMime] = useState<string>('image/jpeg');
  const [writeFolderCover, setWriteFolderCover] = useState(false);

  const limit = 100;

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    fetchInventory({ search, limit, offset })
      .then((res) => {
        if (!cancelled) {
          setTracks(res.tracks);
          setTotal(res.total);
        }
      })
      .catch(() => {
        if (!cancelled) setTracks([]);
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [search, offset]);

  // Initial fetch + live polling while batch AcoustID is running
  useEffect(() => {
    let mounted = true;
    const poll = async () => {
      try {
        const res = await fetchBatchIdentifyStatus();
        if (!mounted) return;
        setBatchProgress(res.progress);
        setUnlabeledCount(res.unlabeled_count);
        if (res.unmatched_count != null) {
          setUnmatchedCount(res.unmatched_count);
        }
        if (res.progress.active || res.progress.results.length > 0) {
          setShowBatchPanel(true);
        }
      } catch {
        // ignore
      }
    };
    void poll();
    const timer = window.setInterval(() => {
      if (batchProgress?.active) {
        void poll();
      }
    }, 800);
    return () => {
      mounted = false;
      window.clearInterval(timer);
    };
  }, [batchProgress?.active]);

  const selectedTrackList = useMemo(() => {
    const checkedPaths = Object.keys(selectedPaths).filter((p) => selectedPaths[p]);
    if (checkedPaths.length === 0) return [];
    const byPath = new Map(tracks.map((t) => [t.path, t]));
    if (inspectedTrack) byPath.set(inspectedTrack.path, inspectedTrack);
    return checkedPaths
      .map((p) => byPath.get(p))
      .filter((t): t is LocalTrackRecord => Boolean(t));
  }, [tracks, selectedPaths, inspectedTrack]);

  const checkedPathList = useMemo(
    () => Object.keys(selectedPaths).filter((p) => selectedPaths[p]),
    [selectedPaths],
  );

  const inspectSingleTrack = async (t: LocalTrackRecord) => {
    setInspectedTrack(t);
    setSelectedPaths({ [t.path]: true });
    setIdentityReport(null);
    setIdentityError(null);
    setLoadingTags(true);
    void getTrackAudioStreamUrl(t.path).then((url) => {
      setAudioPreviewUrl(url);
      setAudioPreviewPath(t.path);
    });

    const parsedArtists: string[] = (() => {
      try {
        return JSON.parse(t.artists_json);
      } catch {
        return [];
      }
    })();
    setTitle(t.title || '');
    setArtist(parsedArtists[0] || t.album_artist || '');
    setAlbum(t.album_title || '');
    setAlbumArtist(t.album_artist || parsedArtists[0] || '');
    setYear(t.release_year ? String(t.release_year) : '');
    setGenre('');
    setIsrc('');

    try {
      const res = await fetchTrackTags(t.path);
      setActiveTagSnap(res.tags);
      if (res.tags.title) setTitle(res.tags.title);
      if (res.tags.artist) setArtist(res.tags.artist);
      if (res.tags.album) setAlbum(res.tags.album);
      if (res.tags.album_artist) setAlbumArtist(res.tags.album_artist);
      if (res.tags.year) setYear(String(res.tags.year));
      if (res.tags.genre) setGenre(res.tags.genre);
      if (res.tags.isrc) setIsrc(res.tags.isrc);
    } catch {
      setActiveTagSnap(null);
    } finally {
      setLoadingTags(false);
    }
  };

  useEffect(() => {
    if (!focusedTrack?.track) return;
    const t = focusedTrack.track;
    setTracks((prev) => (prev.some((x) => x.path === t.path) ? prev : [t, ...prev]));
    void inspectSingleTrack(t);
  }, [focusedTrack?.nonce]);

  const isDirectPathQuery = useMemo(() => {
    const q = search.trim();
    return q.startsWith('/') || q.startsWith('file://') || /^[A-Za-z]:\\/.test(q);
  }, [search]);

  const handleOpenDirectPath = async () => {
    const q = search.trim();
    if (!q) return;
    setResolvingPath(true);
    setIdentityError(null);
    try {
      const res = await resolveTrackByPath(q);
      if (!res.ok || !res.track) {
        setIdentityError(res.error || 'Could not resolve track path');
        return;
      }
      setTracks((prev) =>
        prev.some((x) => x.path === res.track.path) ? prev : [res.track, ...prev],
      );
      await inspectSingleTrack(res.track);
    } catch (e) {
      setIdentityError(e instanceof Error ? e.message : 'Failed to open track path');
    } finally {
      setResolvingPath(false);
    }
  };

  const handleRunAcoustId = async () => {
    if (!inspectedTrack) return;
    setIdentifying(true);
    setIdentityError(null);
    try {
      const res = await identifyTrack(inspectedTrack.path);
      setIdentityReport(res.report);
      if (res.report.candidates[0]) {
        applyCandidateToForm(res.report.candidates[0]);
      }
    } catch (e) {
      setIdentityError(e instanceof Error ? e.message : 'AcoustID lookup failed');
    } finally {
      setIdentifying(false);
    }
  };

  const handleStartBatchIdentify = async (mode: 'selected' | 'unlabeled' | 'unmatched_rescue') => {
    setIdentityError(null);
    setShowBatchPanel(true);
    try {
      const res = await startBatchIdentify({
        mode,
        paths: mode === 'selected' ? checkedPathList : undefined,
        fetch_isrc: batchFetchIsrc,
        force_refresh: batchForceRefresh,
      });
      setBatchProgress(res.progress);
    } catch (e) {
      setIdentityError(e instanceof Error ? e.message : 'Batch AcoustID start failed');
    }
  };

  const handleStopBatchIdentify = async () => {
    try {
      const res = await stopBatchIdentify();
      setBatchProgress(res.progress);
    } catch {
      // ignore
    }
  };

  const buildStagedOpFromBatchItem = (
    item: BatchTrackIdentityItem,
    c: IdentityReleaseCandidate,
    moveToCanonicalFolder: boolean,
  ): StagedOperationInput => {
    const patch: TagPatch = {
      title: c.title,
      artist: c.artist,
      album: c.album,
      album_artist: c.album_artist || c.artist,
      write_folder_cover: false,
    };
    if (c.track_number) patch.track_number = c.track_number;
    if (c.track_total) patch.track_total = c.track_total;
    if (c.disc_number) patch.disc_number = c.disc_number;
    if (c.year) patch.year = c.year;
    const isrcVal = c.isrc || item.isrcs[0];
    if (isrcVal) patch.isrc = isrcVal;

    const tag_diffs: TagFieldDiff[] = [];
    if (patch.title && patch.title !== item.current_title) {
      tag_diffs.push({ field: 'Title', old_value: item.current_title, new_value: patch.title });
    }
    if (patch.artist && patch.artist !== item.current_artist) {
      tag_diffs.push({ field: 'Artist', old_value: item.current_artist, new_value: patch.artist });
    }
    if (patch.album && patch.album !== item.current_album) {
      tag_diffs.push({ field: 'Album', old_value: item.current_album, new_value: patch.album });
    }
    if (patch.album_artist && patch.album_artist !== item.current_artist) {
      tag_diffs.push({
        field: 'Album Artist',
        old_value: item.current_artist,
        new_value: patch.album_artist,
      });
    }
    if (patch.year) {
      tag_diffs.push({ field: 'Year', old_value: '', new_value: String(patch.year) });
    }
    if (patch.isrc) {
      tag_diffs.push({ field: 'ISRC', old_value: '', new_value: patch.isrc });
    }

    let new_path: string | null = null;
    if (moveToCanonicalFolder && item.mount_root) {
      const ext = item.codec || 'mp3';
      const safeArtist = (patch.album_artist || patch.artist || 'Unknown Artist')
        .replace(/[/\\:*?"<>|]/g, '_')
        .trim();
      const safeAlb = (patch.album || 'Unknown Album')
        .replace(/[/\\:*?"<>|]/g, '_')
        .trim();
      const safeTitle = (patch.title || item.current_title || 'Track')
        .replace(/[/\\:*?"<>|]/g, '_')
        .trim();
      const trackPrefix = c.track_number ? `${String(c.track_number).padStart(2, '0')} ` : '';
      const candidatePath = `${item.mount_root}/${safeArtist}/${safeAlb}/${trackPrefix}${safeTitle}.${ext}`;
      if (candidatePath !== item.path) {
        new_path = candidatePath;
      }
    }

    return {
      kind: new_path ? 'move_rename' : 'tag_edit',
      mount_root: item.mount_root,
      old_path: item.path,
      new_path,
      tag_patch: patch,
      tag_diffs,
      old_art_summary: null,
      new_art_summary: null,
      signals: [
        `Batch Chromaprint (${item.fingerprint_short_hash})`,
        ...c.signals,
      ],
    };
  };

  const handleStageAllBatchMatches = (moveToCanonicalFolder: boolean, minAcoustIdScore = 0.0) => {
    if (!batchProgress) return;
    const ops: StagedOperationInput[] = [];
    for (const item of batchProgress.results) {
      if (item.candidates.length === 0) continue;
      const idx = chosenCandidateIdx[item.path] ?? 0;
      const cand = item.candidates[idx] ?? item.candidates[0];
      if (!cand || cand.acoustid_score < minAcoustIdScore) continue;
      ops.push(buildStagedOpFromBatchItem(item, cand, moveToCanonicalFolder));
    }
    if (ops.length > 0) {
      onStage(ops);
    }
  };

  const applyCandidateToForm = (c: IdentityReleaseCandidate, useEnglish = false) => {
    setTitle(c.title);
    const chosenArtist = useEnglish ? c.english_artist || c.artist : c.artist;
    const chosenAlbum = useEnglish ? c.english_album || c.album : c.album;
    const chosenAlbumArtist = useEnglish
      ? c.english_artist || c.album_artist || c.artist
      : c.album_artist;
    setArtist(chosenArtist);
    setAlbum(chosenAlbum);
    setAlbumArtist(chosenAlbumArtist);
    if (c.year) setYear(String(c.year));
    if (c.isrc) setIsrc(c.isrc);
  };

  const handleArtFileSelect = (e: React.ChangeEvent<HTMLInputElement>) => {
    const file = e.target.files?.[0];
    if (!file) return;
    setNewArtMime(file.type || 'image/jpeg');
    const reader = new FileReader();
    reader.onload = () => {
      if (typeof reader.result === 'string') {
        setNewArtDataUrl(reader.result);
      }
    };
    reader.readAsDataURL(file);
  };

  const handleStageEdits = (moveToCanonicalFolder = false) => {
    if (selectedTrackList.length === 0) return;
    const patch: TagPatch = { write_folder_cover: writeFolderCover };
    if (title.trim()) patch.title = title.trim();
    if (artist.trim()) patch.artist = artist.trim();
    if (album.trim()) patch.album = album.trim();
    if (albumArtist.trim()) patch.album_artist = albumArtist.trim();
    if (year.trim() && /^\d{4}$/.test(year.trim())) patch.year = Number(year.trim());
    if (genre.trim()) patch.genre = genre.trim();
    if (isrc.trim()) patch.isrc = isrc.trim().toUpperCase();
    if (newArtDataUrl) {
      patch.artwork_base64 = newArtDataUrl;
      patch.artwork_mime = newArtMime;
    }

    const items: StagedOperationInput[] = selectedTrackList.map((t) => {
      const tag_diffs: TagFieldDiff[] = [];
      if (patch.title && patch.title !== t.title)
        tag_diffs.push({ field: 'Title', old_value: t.title, new_value: patch.title });
      if (patch.artist)
        tag_diffs.push({ field: 'Artist', old_value: t.artists_json, new_value: patch.artist });
      if (patch.album && patch.album !== t.album_title)
        tag_diffs.push({ field: 'Album', old_value: t.album_title, new_value: patch.album });
      if (patch.album_artist && patch.album_artist !== (t.album_artist ?? ''))
        tag_diffs.push({
          field: 'Album Artist',
          old_value: t.album_artist ?? '',
          new_value: patch.album_artist,
        });
      if (patch.year != null && patch.year !== t.release_year)
        tag_diffs.push({
          field: 'Year',
          old_value: String(t.release_year ?? ''),
          new_value: String(patch.year),
        });
      if (patch.genre) tag_diffs.push({ field: 'Genre', old_value: '', new_value: patch.genre });
      if (patch.isrc) tag_diffs.push({ field: 'ISRC', old_value: '', new_value: patch.isrc });

      let new_path: string | null = null;
      if (moveToCanonicalFolder && t.mount_root && (patch.album_artist || patch.artist) && patch.album) {
        const ext = t.codec || 'mp3';
        const safeArtist = (patch.album_artist || patch.artist || 'Unknown Artist').replace(/[/\\:*?"<>|]/g, '_');
        const safeAlb = (patch.album || 'Unknown Album').replace(/[/\\:*?"<>|]/g, '_');
        const safeTitle = (patch.title || t.title || 'Track').replace(/[/\\:*?"<>|]/g, '_');
        new_path = `${t.mount_root}/${safeArtist}/${safeAlb}/${safeTitle}.${ext}`;
      }

      return {
        kind: new_path
          ? 'move_rename'
          : newArtDataUrl && tag_diffs.length === 0
            ? 'art_embed'
            : 'tag_edit',
        mount_root: t.mount_root,
        old_path: t.path,
        new_path,
        tag_patch: patch,
        tag_diffs,
        old_art_summary: t.art_hash ? `Embedded (${t.art_hash})` : 'No embedded art',
        new_art_summary: newArtDataUrl ? `Embed ${newArtMime} into track metadata` : null,
        signals: identityReport ? ['Chromaprint / AcoustID + Inspector'] : ['Track Inspector / Editor'],
      };
    });

    onStage(items);
  };

  const filteredBatchResults = useMemo(() => {
    if (!batchProgress) return [];
    const q = batchSearch.trim().toLowerCase();
    return batchProgress.results.filter((item) => {
      if (batchFilter === 'matched' && item.candidates.length === 0) return false;
      if (batchFilter === 'unmatched' && item.candidates.length > 0) return false;
      if (q) {
        const c = item.candidates[0];
        const hay = `${item.path} ${item.current_title} ${item.current_artist} ${item.current_album} ${c?.title ?? ''} ${c?.artist ?? ''} ${c?.album ?? ''}`.toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [batchProgress, batchFilter, batchSearch]);

  return (
    <div>
      <div className="card-header">
        <div>
          <h2 style={{ margin: 0, fontSize: 16 }}>Library Browser, Track Inspector &amp; Batch AcoustID</h2>
          <p className="muted" style={{ margin: '4px 0 0' }}>
            Showing {tracks.length} of {total.toLocaleString()} cached tracks. Check rows (or use <strong>Batch Identify All Unlabeled</strong>) to run rate-limited Chromaprint / AcoustID identification.
          </p>
        </div>
        <div className="row-gap">
          <input
            className="input"
            style={{ width: 270 }}
            placeholder="Search title, artist, album, or paste /path or file://…"
            value={search}
            onChange={(e) => {
              setOffset(0);
              setSearch(e.target.value);
            }}
            onKeyDown={(e) => {
              if (e.key === 'Enter' && isDirectPathQuery) {
                void handleOpenDirectPath();
              }
            }}
          />
          {isDirectPathQuery && (
            <button
              className="btn primary"
              disabled={resolvingPath}
              onClick={() => void handleOpenDirectPath()}
              title="Probe this exact path directly from disk even if not yet synced"
            >
              {resolvingPath ? 'Opening…' : 'Open Path'}
            </button>
          )}
          <button
            className="btn"
            disabled={offset === 0}
            onClick={() => setOffset(Math.max(0, offset - limit))}
          >
            Prev
          </button>
          <button
            className="btn"
            disabled={offset + limit >= total}
            onClick={() => setOffset(offset + limit)}
          >
            Next
          </button>
        </div>
      </div>

      {/* Batch Chromaprint / AcoustID Action Bar */}
      <div className="card" style={{ marginBottom: 12, borderColor: 'rgba(245, 158, 11, 0.45)' }}>
        <div className="card-header" style={{ marginBottom: showBatchPanel ? 10 : 0 }}>
          <div>
            <div className="row-gap">
              <strong>Batch Chromaprint / AcoustID Identification</strong>
              <span className="pill ok">Paced &le; 2.7 req/sec (360 ms)</span>
              <span className="pill">SQLite Cache Enabled</span>
              {unlabeledCount > 0 && (
                <span className="pill warn">
                  {unlabeledCount.toLocaleString()} Unlabeled / Unknown / Mojibake Tracks
                </span>
              )}
            </div>
            <div className="muted" style={{ fontSize: 11, marginTop: 3 }}>
              <strong>Workflow:</strong>{' '}
              <span className="pill">1. Identify / Rescue</span> →{' '}
              <span className="pill">2. Click &ldquo;Stage Matches&rdquo; (moves proposals to right-hand Staging Queue)</span> →{' '}
              <span className="pill">3. Click &ldquo;Apply&rdquo; in Staging Queue to write tags &amp; move files on disk</span>
            </div>
          </div>
          <div className="row-gap">
            <label className="muted" style={{ fontSize: 11, display: 'flex', alignItems: 'center', gap: 4 }}>
              <input
                type="checkbox"
                checked={batchFetchIsrc}
                onChange={(e) => setBatchFetchIsrc(e.target.checked)}
              />
              Hydrate MusicBrainz ISRC (+1.1s/match)
            </label>
            <label className="muted" style={{ fontSize: 11, display: 'flex', alignItems: 'center', gap: 4 }}>
              <input
                type="checkbox"
                checked={batchForceRefresh}
                onChange={(e) => setBatchForceRefresh(e.target.checked)}
              />
              Force Re-query
            </label>
            {checkedPathList.length > 0 && (
              <button
                className="btn warn"
                disabled={Boolean(batchProgress?.active)}
                onClick={() => handleStartBatchIdentify('selected')}
              >
                Batch Identify Checked ({checkedPathList.length})
              </button>
            )}
            <button
              className="btn primary"
              disabled={Boolean(batchProgress?.active)}
              onClick={() => handleStartBatchIdentify('unlabeled')}
            >
              Batch Identify All Unlabeled ({unlabeledCount || '…'})
            </button>
            {(unmatchedCount > 0 || (batchProgress && batchProgress.unmatched_count > 0)) && (
              <button
                className="btn warn"
                disabled={Boolean(batchProgress?.active)}
                onClick={() => handleStartBatchIdentify('unmatched_rescue')}
              >
                Second-Pass Rescue Unmatched ({unmatchedCount || batchProgress?.unmatched_count})
              </button>
            )}
            {batchProgress?.active && (
              <button className="btn danger" onClick={handleStopBatchIdentify}>
                Pause / Stop
              </button>
            )}
            {batchProgress && batchProgress.results.length > 0 && (
              <button className="btn" onClick={() => setShowBatchPanel((v) => !v)}>
                {showBatchPanel ? 'Hide Results' : `Show Results (${batchProgress.results.length})`}
              </button>
            )}
          </div>
        </div>

        {showBatchPanel && batchProgress && (
          <div>
            {/* Progress & Metrics Bar */}
            <div className="diff-box" style={{ marginBottom: 10 }}>
              <div
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                  flexWrap: 'wrap',
                  gap: 8,
                  marginBottom: 6,
                }}
              >
                <div className="row-gap">
                  <span className={`pill ${batchProgress.active ? 'warn' : 'ok'}`}>
                    {batchProgress.active ? 'RUNNING' : batchProgress.cancelled ? 'PAUSED' : 'IDLE / READY'}
                  </span>
                  <strong>
                    {batchProgress.processed_tracks} / {batchProgress.total_tracks} Processed
                  </strong>
                  <span className="pill ok">{batchProgress.matched_count} Matched</span>
                  <span className="pill accent">{batchProgress.cached_hits} From Cache</span>
                  <span className="pill">{batchProgress.unmatched_count} No Match</span>
                  {batchProgress.error_count > 0 && (
                    <span className="pill danger">{batchProgress.error_count} Errors</span>
                  )}
                </div>
                <div className="row-gap">
                  <button
                    className="btn primary"
                    disabled={batchProgress.matched_count === 0}
                    onClick={() => handleStageAllBatchMatches(true, 0.0)}
                  >
                    Stage All Matched ({batchProgress.matched_count}) — Tag + Move to Artist/Album
                  </button>
                  <button
                    className="btn"
                    disabled={batchProgress.matched_count === 0}
                    onClick={() => handleStageAllBatchMatches(false, 0.0)}
                  >
                    Stage All Matched ({batchProgress.matched_count}) — Tag Only
                  </button>
                </div>
              </div>

              {batchProgress.total_tracks > 0 && (
                <div
                  style={{
                    height: 6,
                    background: '#1e2433',
                    borderRadius: 4,
                    overflow: 'hidden',
                    marginBottom: 6,
                  }}
                >
                  <div
                    style={{
                      height: '100%',
                      width: `${Math.min(
                        100,
                        Math.round(
                          (batchProgress.processed_tracks / Math.max(1, batchProgress.total_tracks)) * 100,
                        ),
                      )}%`,
                      background: 'var(--accent)',
                      transition: 'width 0.3s ease',
                    }}
                  />
                </div>
              )}

              <div className="muted" style={{ fontSize: 11 }}>
                {batchProgress.message}
                {batchProgress.current_path && (
                  <>
                    {' '}
                    · <code>{batchProgress.current_path}</code>
                  </>
                )}
              </div>
            </div>

            {/* Filter tabs for Batch Results */}
            {batchProgress.results.length > 0 && (
              <div>
                <div className="row-gap" style={{ marginBottom: 8 }}>
                  <span className="muted" style={{ fontSize: 11 }}>Show:</span>
                  <button
                    className={`btn ${batchFilter === 'matched' ? 'primary' : ''}`}
                    onClick={() => setBatchFilter('matched')}
                  >
                    Matched ({batchProgress.matched_count})
                  </button>
                  <button
                    className={`btn ${batchFilter === 'unmatched' ? 'primary' : ''}`}
                    onClick={() => setBatchFilter('unmatched')}
                  >
                    Unmatched / Errors ({batchProgress.unmatched_count + batchProgress.error_count})
                  </button>
                  <button
                    className={`btn ${batchFilter === 'all' ? 'primary' : ''}`}
                    onClick={() => setBatchFilter('all')}
                  >
                    All ({batchProgress.results.length})
                  </button>
                  <input
                    className="input"
                    style={{ width: 240, marginLeft: 'auto', padding: '4px 8px', fontSize: 12 }}
                    placeholder="Filter results by title, artist, album, or path…"
                    value={batchSearch}
                    onChange={(e) => setBatchSearch(e.target.value)}
                  />
                  <span className="muted" style={{ fontSize: 11 }}>
                    Showing {filteredBatchResults.length} row(s)
                  </span>
                </div>

                <div style={{ maxHeight: 380, overflowY: 'auto', border: '1px solid #242938', borderRadius: 6 }}>
                  <table className="data-table">
                    <thead>
                      <tr>
                        <th>Current File / Existing Tags</th>
                        <th>Identified Match &amp; Release Switcher</th>
                        <th>Contextual Signals</th>
                        <th>Stage</th>
                      </tr>
                    </thead>
                    <tbody>
                      {filteredBatchResults.map((item) => {
                        const selIdx = chosenCandidateIdx[item.path] ?? 0;
                        const activeCand = item.candidates[selIdx] ?? item.candidates[0];
                        return (
                          <tr key={item.path}>
                            <td>
                              <div>
                                <strong>{item.current_title || 'Untitled'}</strong>{' '}
                                <span className="muted">
                                  ({item.current_artist || 'Unknown'} · {item.current_album || 'Unknown'})
                                </span>
                              </div>
                              <div className="muted" style={{ fontSize: 10 }}>
                                <code>{item.path}</code>
                              </div>
                            </td>
                            <td>
                              {activeCand ? (
                                <div>
                                  <div>
                                    <strong>{activeCand.title}</strong> — {activeCand.artist} ·{' '}
                                    <em>{activeCand.album}</em>{' '}
                                    <span className="pill">{activeCand.release_kind}</span>
                                    {activeCand.year && <span className="pill">{activeCand.year}</span>}
                                  </div>
                                  {item.candidates.length > 1 && (
                                    <select
                                      className="input"
                                      style={{ marginTop: 4, padding: '2px 6px', fontSize: 11 }}
                                      value={selIdx}
                                      onChange={(e) =>
                                        setChosenCandidateIdx((prev) => ({
                                          ...prev,
                                          [item.path]: Number(e.target.value),
                                        }))
                                      }
                                    >
                                      {item.candidates.map((c, idx) => (
                                        <option key={`${c.mb_recording_id}-${c.album}-${idx}`} value={idx}>
                                          #{idx + 1}: {c.album} ({c.release_kind}
                                          {c.year ? `, ${c.year}` : ''}) — Score {c.contextual_score}
                                        </option>
                                      ))}
                                    </select>
                                  )}
                                </div>
                              ) : (
                                <span className="muted">
                                  {item.note || 'No AcoustID recording match'}
                                </span>
                              )}
                            </td>
                            <td>
                              {activeCand ? (
                                <div className="row-gap" style={{ flexWrap: 'wrap' }}>
                                  {item.status === 'cached' && (
                                    <span className="pill accent">Cached</span>
                                  )}
                                  {activeCand.signals.map((sig) => (
                                    <span key={sig} className="pill ok">
                                      {sig}
                                    </span>
                                  ))}
                                </div>
                              ) : (
                                <span className="pill">{item.status}</span>
                              )}
                            </td>
                            <td>
                              {activeCand && (
                                <div className="row-gap">
                                  <button
                                    className="btn primary"
                                    onClick={() =>
                                      onStage([buildStagedOpFromBatchItem(item, activeCand, true)])
                                    }
                                  >
                                    Stage Move+Tag
                                  </button>
                                  <button
                                    className="btn"
                                    onClick={() =>
                                      onStage([buildStagedOpFromBatchItem(item, activeCand, false)])
                                    }
                                  >
                                    Tag Only
                                  </button>
                                </div>
                              )}
                            </td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>
              </div>
            )}
          </div>
        )}
      </div>

      <div className="row-gap" style={{ marginBottom: 12 }}>
        <span className="muted" style={{ fontSize: 11 }}>Quick Filters:</span>
        <button className="btn" onClick={() => { setOffset(0); setSearch(''); }}>
          All Tracks
        </button>
        <button className="btn" onClick={() => { setOffset(0); setSearch('/Unknown/'); }}>
          /Unknown/ Folder
        </button>
        <button className="btn" onClick={() => { setOffset(0); setSearch('????'); }}>
          Mojibake (????)
        </button>
        <button className="btn" onClick={() => { setOffset(0); setSearch('Greatest Hits'); }}>
          Greatest Hits
        </button>
      </div>

      <div
        style={{
          display: 'grid',
          gridTemplateColumns:
            inspectedTrack || selectedTrackList.length > 0
              ? 'minmax(0, 1fr) 410px'
              : 'minmax(0, 1fr)',
          gap: 14,
          alignItems: 'start',
        }}
      >
        <div className="card" style={{ padding: 0, overflow: 'hidden', marginBottom: 0 }}>
          <table className="data-table">
            <thead>
              <tr>
                <th style={{ width: 32 }}>
                  <input
                    type="checkbox"
                    checked={tracks.length > 0 && tracks.every((t) => selectedPaths[t.path])}
                    onChange={(e) => {
                      const checked = e.target.checked;
                      const next: Record<string, boolean> = {};
                      if (checked) tracks.forEach((t) => (next[t.path] = true));
                      setSelectedPaths(next);
                    }}
                  />
                </th>
                <th>Title</th>
                <th>Album Artist</th>
                <th>Album</th>
                <th>Codec</th>
                <th>Art</th>
                <th>Actions</th>
              </tr>
            </thead>
            <tbody>
              {loading ? (
                <tr>
                  <td colSpan={7} className="muted">Loading inventory…</td>
                </tr>
              ) : (
                tracks.map((t) => (
                  <tr
                    key={t.uri}
                    style={
                      inspectedTrack?.path === t.path
                        ? { background: 'rgba(46, 196, 182, 0.14)' }
                        : undefined
                    }
                  >
                    <td>
                      <input
                        type="checkbox"
                        checked={Boolean(selectedPaths[t.path])}
                        onChange={(e) =>
                          setSelectedPaths((prev) => ({ ...prev, [t.path]: e.target.checked }))
                        }
                      />
                    </td>
                    <td>
                      <div>{t.title}</div>
                      <div className="muted" style={{ fontSize: 10 }}>{t.path}</div>
                    </td>
                    <td>{t.album_artist || t.artists_json}</td>
                    <td>{t.album_title}</td>
                    <td><span className="pill">{t.codec.toUpperCase()}</span></td>
                    <td>{t.art_hash ? <span className="pill ok">Yes</span> : <span className="pill warn">Missing</span>}</td>
                    <td>
                      <div className="row-gap">
                        <button
                          className="btn"
                          title="Listen / Preview Audio"
                          onClick={() => void inspectSingleTrack(t)}
                        >
                          ▶ Listen
                        </button>
                        <button className="btn primary" onClick={() => void inspectSingleTrack(t)}>
                          Inspect / ID
                        </button>
                        <button className="btn" onClick={() => void revealPathInOs(t.path)}>
                          Reveal
                        </button>
                      </div>
                    </td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </div>

        {(inspectedTrack || selectedTrackList.length > 0) && (
          <div
            className="card"
            style={{
              borderColor: 'var(--accent)',
              position: 'sticky',
              top: 12,
              maxHeight: 'calc(100vh - 96px)',
              overflowY: 'auto',
              marginBottom: 0,
            }}
          >
            <div className="card-header" style={{ alignItems: 'flex-start' }}>
              <div style={{ minWidth: 0, flex: 1 }}>
                <div className="row-gap" style={{ flexWrap: 'wrap' }}>
                  <strong>
                    {inspectedTrack && selectedTrackList.length <= 1
                      ? `Track Inspector`
                      : `${selectedTrackList.length} Track(s) Checked`}
                  </strong>
                  {loadingTags && <span className="pill">Reading tags…</span>}
                  {activeTagSnap && selectedTrackList.length <= 1 && (
                    <>
                      <span className="pill">{activeTagSnap.codec.toUpperCase()}</span>
                      {activeTagSnap.bitrate_kbps && (
                        <span className="pill">{activeTagSnap.bitrate_kbps} kbps</span>
                      )}
                      {activeTagSnap.sample_rate_hz && (
                        <span className="pill">{activeTagSnap.sample_rate_hz} Hz</span>
                      )}
                      <span className="pill">
                        {Math.round(activeTagSnap.duration_ms / 1000)}s
                      </span>
                    </>
                  )}
                </div>
                {inspectedTrack && selectedTrackList.length <= 1 && (
                  <div
                    className="muted"
                    style={{
                      fontSize: 10.5,
                      marginTop: 4,
                      wordBreak: 'break-all',
                    }}
                  >
                    <code>{inspectedTrack.path}</code>
                  </div>
                )}
              </div>
              <button
                className="btn"
                onClick={() => {
                  setInspectedTrack(null);
                  setSelectedPaths({});
                  setIdentityReport(null);
                  setAudioPreviewUrl(null);
                }}
              >
                ×
              </button>
            </div>

            {/* Built-in Audio Preview Player */}
            {audioPreviewUrl && inspectedTrack && selectedTrackList.length <= 1 && (
              <div
                className="diff-box"
                style={{
                  marginBottom: 10,
                  padding: '8px 10px',
                  borderColor: 'rgba(46, 196, 182, 0.35)',
                }}
              >
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    marginBottom: 4,
                  }}
                >
                  <span style={{ fontSize: 11, fontWeight: 600 }}>
                    Audio Preview: {inspectedTrack.title}
                  </span>
                  <button
                    className="btn"
                    style={{ padding: '2px 7px', fontSize: 10.5 }}
                    onClick={() => void revealPathInOs(inspectedTrack.path)}
                  >
                    Reveal in Finder
                  </button>
                </div>
                <audio
                  key={audioPreviewPath ?? audioPreviewUrl}
                  controls
                  preload="metadata"
                  src={audioPreviewUrl}
                  style={{ width: '100%', height: 32 }}
                />
              </div>
            )}

            <div className="row-gap" style={{ flexWrap: 'wrap', marginBottom: 10 }}>
              {selectedTrackList.length > 1 ? (
                <button
                  className="btn warn"
                  style={{ width: '100%' }}
                  disabled={Boolean(batchProgress?.active)}
                  onClick={() => handleStartBatchIdentify('selected')}
                >
                  Batch Identify {selectedTrackList.length} Checked Tracks via AcoustID
                </button>
              ) : (
                inspectedTrack && (
                  <button
                    className="btn warn"
                    style={{ width: '100%' }}
                    onClick={handleRunAcoustId}
                    disabled={identifying}
                  >
                    {identifying
                      ? 'Fingerprinting (Chromaprint)…'
                      : 'Identify via Chromaprint / AcoustID + Folder Rescue'}
                  </button>
                )
              )}
            </div>

            {identityError && (
              <div className="diff-box" style={{ color: '#fda4af', marginBottom: 8 }}>
                AcoustID Error: {identityError}
              </div>
            )}

            {identityReport && (
              <div className="diff-box" style={{ marginBottom: 10 }}>
                <div className="row-gap" style={{ flexWrap: 'wrap', marginBottom: 6 }}>
                  <span className="pill accent">
                    ID: {identityReport.fingerprint_short_hash}
                    {identityReport.duration_sec > 0 ? ` (${identityReport.duration_sec}s)` : ''}
                  </span>
                  {identityReport.isrcs.map((code) => (
                    <span key={code} className="pill ok">
                      ISRC: {code}
                    </span>
                  ))}
                </div>
                {identityReport.note && (
                  <div className="muted" style={{ fontSize: 11, marginBottom: 6 }}>
                    {identityReport.note}
                  </div>
                )}
                {identityReport.candidates.map((c, idx) => (
                  <div
                    key={`${c.mb_recording_id}-${c.album}-${idx}`}
                    style={{
                      display: 'flex',
                      flexDirection: 'column',
                      padding: '6px 0',
                      borderTop: '1px solid #242938',
                      gap: 4,
                    }}
                  >
                    <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'flex-start', gap: 6 }}>
                      <div style={{ fontSize: 12 }}>
                        <strong>{c.title}</strong> — {c.artist}
                        <div>
                          <em>{c.album}</em>{' '}
                          <span className="pill">{c.release_kind}</span>
                          {c.year && <span className="pill">{c.year}</span>}
                        </div>
                        {(c.english_album || c.english_artist) && (
                          <div style={{ fontSize: 11, color: 'var(--accent)', marginTop: 2 }}>
                            English: {c.english_album || c.album}
                            {c.english_artist ? ` — ${c.english_artist}` : ''}
                          </div>
                        )}
                      </div>
                      <div className="row-gap" style={{ gap: 4, flexShrink: 0 }}>
                        {(c.english_album || c.english_artist) && (
                          <button
                            className="btn"
                            style={{ padding: '3px 8px', fontSize: 11 }}
                            onClick={() => applyCandidateToForm(c, true)}
                            title="Populate the form with the English localized Album / Artist tags"
                          >
                            Use English
                          </button>
                        )}
                        <button className="btn primary" style={{ padding: '3px 8px' }} onClick={() => applyCandidateToForm(c)}>
                          Use
                        </button>
                      </div>
                    </div>
                    <div className="row-gap" style={{ flexWrap: 'wrap' }}>
                      {c.signals.map((sig) => (
                        <span key={sig} className="pill ok" style={{ fontSize: 10 }}>
                          {sig}
                        </span>
                      ))}
                    </div>
                  </div>
                ))}
              </div>
            )}

            <div style={{ display: 'flex', flexDirection: 'column', gap: 7, marginBottom: 10 }}>
              <input className="input" placeholder="Title" value={title} onChange={(e) => setTitle(e.target.value)} />
              <input className="input" placeholder="Artist" value={artist} onChange={(e) => setArtist(e.target.value)} />
              <input className="input" placeholder="Album" value={album} onChange={(e) => setAlbum(e.target.value)} />
              <input className="input" placeholder="Album Artist" value={albumArtist} onChange={(e) => setAlbumArtist(e.target.value)} />
              <div className="row-gap">
                <input className="input" style={{ width: 84 }} placeholder="Year" value={year} onChange={(e) => setYear(e.target.value)} />
                <input className="input" style={{ flex: 1 }} placeholder="Genre" value={genre} onChange={(e) => setGenre(e.target.value)} />
                <input className="input" style={{ width: 120 }} placeholder="ISRC" value={isrc} onChange={(e) => setIsrc(e.target.value)} />
              </div>
            </div>

            <div className="art-compare" style={{ marginBottom: 10 }}>
              <div>
                <div className="muted" style={{ fontSize: 10, marginBottom: 3 }}>OLD ART</div>
                {activeTagSnap?.art_preview_data_url ? (
                  <img className="art-thumb" src={activeTagSnap.art_preview_data_url} alt="Old Artwork" />
                ) : (
                  <div className="art-thumb">None</div>
                )}
              </div>
              <span className="muted">→</span>
              <div>
                <div className="muted" style={{ fontSize: 10, marginBottom: 3 }}>NEW ART</div>
                {newArtDataUrl ? (
                  <img className="art-thumb" src={newArtDataUrl} alt="New Artwork" />
                ) : (
                  <div className="art-thumb">Unchanged</div>
                )}
              </div>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 6, minWidth: 0 }}>
                <input type="file" accept="image/jpeg,image/png,image/webp" onChange={handleArtFileSelect} />
                <label style={{ fontSize: 10.5 }} className="muted">
                  <input
                    type="checkbox"
                    checked={writeFolderCover}
                    onChange={(e) => setWriteFolderCover(e.target.checked)}
                  />{' '}
                  Write <code>cover.jpg</code> in folder
                </label>
              </div>
            </div>

            <div className="row-gap" style={{ flexWrap: 'wrap' }}>
              <button className="btn" style={{ flex: 1 }} onClick={() => handleStageEdits(false)}>
                Stage Tag/Art Only
              </button>
              <button className="btn primary" style={{ flex: 1 }} onClick={() => handleStageEdits(true)}>
                Stage Tag + Move Folder
              </button>
            </div>
          </div>
        )}
      </div>
    </div>
  );
};
