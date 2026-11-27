import React, { useCallback, useEffect, useState } from 'react';
import {
  ApplyProgressSnapshot,
  applyStagedBatch,
  ArtistRebuildProposal,
  clearStagedOperations,
  CollectionCoherenceProposal,
  deleteEmptyFolders,
  deleteStagedOperation,
  EmptyDirectoryEntry,
  fetchApplyProgress,
  fetchEmptyFolders,
  fetchJournals,
  fetchScanProgress,
  fetchStaging,
  fetchStatus,
  FormatVariantGroup,
  PreflightReport,
  probeMounts,
  recordDecision,
  revealPathInOs,
  runPreflight,
  scanArtistContainers,
  scanCollectionCoherence,
  scanConsolidation,
  scanFolder,
  ScanProgressSnapshot,
  SplitReleaseGroup,
  StagedOperationInput,
  StagedOperationView,
  stageOperations,
  StatusResponse,
  syncSnapshot,
  undoJournal,
  UndoJournalSummaryRow,
} from './api';
import { ArtistContainersView } from './components/ArtistContainersView';
import { CollectionCoherenceView } from './components/CollectionCoherenceView';
import { CollectionsWorkbenchView } from './components/CollectionsWorkbenchView';
import { ConsolidationView } from './components/ConsolidationView';
import { LibraryEditorView } from './components/LibraryEditorView';
import { StagingPanel } from './components/StagingPanel';
import { TopBar } from './components/TopBar';

type ActiveTab = 'artists' | 'consolidation' | 'coherence' | 'artwork' | 'editor';

export const App: React.FC = () => {
  const [tab, setTab] = useState<ActiveTab>('artists');
  const [status, setStatus] = useState<StatusResponse | null>(null);
  const [syncing, setSyncing] = useState(false);
  const [banner, setBanner] = useState<string | null>(null);

  const [artistProposals, setArtistProposals] = useState<ArtistRebuildProposal[]>([]);
  const [loadingArtists, setLoadingArtists] = useState(false);

  const [formatVariants, setFormatVariants] = useState<FormatVariantGroup[]>([]);
  const [splitReleases, setSplitReleases] = useState<SplitReleaseGroup[]>([]);
  const [loadingConsol, setLoadingConsol] = useState(false);

  const [coherenceProposals, setCoherenceProposals] = useState<CollectionCoherenceProposal[]>([]);
  const [loadingCoherence, setLoadingCoherence] = useState(false);

  const [artworkIssuesCount, setArtworkIssuesCount] = useState<number | null>(null);
  const [catalogRefreshToken, setCatalogRefreshToken] = useState(0);

  const [staged, setStaged] = useState<StagedOperationView[]>([]);
  const [preflight, setPreflight] = useState<PreflightReport | null>(null);
  const [journals, setJournals] = useState<UndoJournalSummaryRow[]>([]);
  const [applying, setApplying] = useState(false);
  const [applyProgress, setApplyProgress] = useState<ApplyProgressSnapshot | null>(null);
  const [scanProgress, setScanProgress] = useState<ScanProgressSnapshot | null>(null);

  // Empty & Junk-Only Directory Auditor Modal state
  const [emptyModalOpen, setEmptyModalOpen] = useState(false);
  const [emptyFolders, setEmptyFolders] = useState<EmptyDirectoryEntry[]>([]);
  const [selectedEmptyPaths, setSelectedEmptyPaths] = useState<Set<string>>(new Set());
  const [loadingEmptyFolders, setLoadingEmptyFolders] = useState(false);
  const [deletingEmptyFolders, setDeletingEmptyFolders] = useState(false);

  const handleOpenEmptyFolders = useCallback(async () => {
    setEmptyModalOpen(true);
    setLoadingEmptyFolders(true);
    try {
      const res = await fetchEmptyFolders();
      if (res.ok) {
        setEmptyFolders(res.empty_folders);
        setSelectedEmptyPaths(new Set(res.empty_folders.map((f) => f.path)));
      }
    } catch (e) {
      setBanner(e instanceof Error ? e.message : 'Failed to scan empty directories');
    } finally {
      setLoadingEmptyFolders(false);
    }
  }, []);

  const handleDeleteSelectedEmptyFolders = async () => {
    const paths = Array.from(selectedEmptyPaths);
    if (paths.length === 0) return;
    setDeletingEmptyFolders(true);
    try {
      const res = await deleteEmptyFolders(paths);
      setBanner(
        `Cleaned up ${res.removed_count} empty / junk-only folder(s) off disk.${
          res.errors.length > 0 ? ` (${res.errors.length} skipped)` : ''
        }`,
      );
      const refreshed = await fetchEmptyFolders();
      if (refreshed.ok) {
        setEmptyFolders(refreshed.empty_folders);
        setSelectedEmptyPaths(new Set(refreshed.empty_folders.map((f) => f.path)));
      }
    } catch (e) {
      setBanner(e instanceof Error ? e.message : 'Failed to delete empty folders');
    } finally {
      setDeletingEmptyFolders(false);
    }
  };

  useEffect(() => {
    if (!applying) return;
    const timer = window.setInterval(async () => {
      try {
        const res = await fetchApplyProgress();
        setApplyProgress(res.progress);
      } catch {
        // ignore transient poll error
      }
    }, 450);
    return () => window.clearInterval(timer);
  }, [applying]);

  useEffect(() => {
    if (!syncing && !scanProgress?.active) return;
    const timer = window.setInterval(async () => {
      try {
        const res = await fetchScanProgress();
        setScanProgress(res.progress);
        setStatus((prev) => (prev ? { ...prev, cached_tracks: res.cached_tracks } : prev));
      } catch {
        // ignore transient poll error
      }
    }, 600);
    return () => window.clearInterval(timer);
  }, [syncing, scanProgress?.active]);

  const refreshAll = useCallback(async () => {
    try {
      const [st, stg, jrn] = await Promise.all([fetchStatus(), fetchStaging(), fetchJournals()]);
      setStatus(st);
      setStaged(stg.items);
      setJournals(jrn.journals);
    } catch (e) {
      setBanner(e instanceof Error ? e.message : 'Failed to connect to librarian-server');
    }
  }, []);

  const refreshScans = useCallback(async () => {
    setLoadingArtists(true);
    setLoadingConsol(true);
    setLoadingCoherence(true);
    try {
      const [ac, con, coh] = await Promise.all([
        scanArtistContainers(),
        scanConsolidation(),
        scanCollectionCoherence(),
      ]);
      setArtistProposals(ac.proposals);
      setFormatVariants(con.report.format_variants);
      setSplitReleases(con.report.split_releases);
      setCoherenceProposals(coh.proposals);
      setCatalogRefreshToken((t) => t + 1);
    } catch (e) {
      setBanner(e instanceof Error ? e.message : 'Scan failed');
    } finally {
      setLoadingArtists(false);
      setLoadingConsol(false);
      setLoadingCoherence(false);
    }
  }, []);

  useEffect(() => {
    refreshAll().then(refreshScans);
  }, [refreshAll, refreshScans]);

  const handleSyncSnapshot = async () => {
    setSyncing(true);
    setBanner(null);
    try {
      const res = await syncSnapshot();
      setBanner(
        `Synced ${res.report.tracks_synced.toLocaleString()} tracks.${
          res.report.offline_mounts_preserved.length > 0
            ? ` Preserved offline cache for: ${res.report.offline_mounts_preserved.join(', ')}`
            : ''
        }`,
      );
      await refreshAll();
      await refreshScans();
    } catch (e) {
      setBanner(e instanceof Error ? e.message : 'Snapshot sync failed');
    } finally {
      setSyncing(false);
    }
  };

  const handleScanFolder = async (path: string) => {
    setSyncing(true);
    setBanner(null);
    try {
      const res = await scanFolder(path);
      setBanner(`Scanned ${res.tracks_scanned.toLocaleString()} audio files from ${path}.`);
      await refreshAll();
      await refreshScans();
    } catch (e) {
      setBanner(e instanceof Error ? e.message : 'Folder scan failed');
    } finally {
      setSyncing(false);
    }
  };

  const handleProbeMounts = async () => {
    await probeMounts();
    await refreshAll();
  };

  const handleStage = async (items: StagedOperationInput[]): Promise<boolean> => {
    try {
      const beforeCount = staged.length;
      await stageOperations(items);
      setPreflight(null);
      const stg = await fetchStaging();
      setStaged(stg.items);
      const netAdded = Math.max(0, stg.items.length - beforeCount);
      const updatedInPlace = Math.max(0, items.length - netAdded);
      setBanner(
        updatedInPlace > 0 && netAdded === 0
          ? `Updated ${updatedInPlace} already-staged operation(s) in-place (Staging Queue: ${stg.items.length} total).`
          : updatedInPlace > 0
            ? `Staged ${netAdded} new operation(s) and updated ${updatedInPlace} in-place (Staging Queue: ${stg.items.length} total).`
            : `Staged ${netAdded} operation(s) into the right-hand Staging Queue (${stg.items.length} total).`,
      );
      await refreshAll();
      return true;
    } catch (e) {
      setBanner(e instanceof Error ? e.message : 'Failed to stage operations');
      return false;
    }
  };

  const handleDismiss = async (clusterKey: string) => {
    await recordDecision(clusterKey, 'dismissed');
    await refreshScans();
  };

  const handlePreflight = async () => {
    const res = await runPreflight();
    setPreflight(res.report);
    await refreshAll();
  };

  const handleApply = async (label: string) => {
    setApplying(true);
    setBanner(null);
    try {
      const res = await applyStagedBatch(label);
      const r = res.report;
      setBanner(
        `Applied ${r.applied_count} operations (Imp sync: ${r.imp_sync_status})${
          r.circuit_breaker_tripped ? ' — SMB Mount Circuit Breaker tripped; remaining ops paused.' : ''
        }`,
      );
      setPreflight(null);
      await refreshAll();
      await refreshScans();
    } catch (e) {
      setBanner(e instanceof Error ? e.message : 'Apply failed');
    } finally {
      setApplying(false);
    }
  };

  const handleUndo = async (id: string) => {
    setApplying(true);
    try {
      const res = await undoJournal(id);
      setBanner(`Restored ${res.report.restored_count} items from undo journal.`);
      await refreshAll();
      await refreshScans();
    } catch (e) {
      setBanner(e instanceof Error ? e.message : 'Undo failed');
    } finally {
      setApplying(false);
    }
  };

  const offlineMounts = status?.mounts.filter((m) => m.health === 'offline_unmounted') ?? [];

  return (
    <div className="app-shell">
      <TopBar
        status={status}
        syncing={syncing}
        onSyncSnapshot={handleSyncSnapshot}
        onScanFolder={handleScanFolder}
        onProbeMounts={handleProbeMounts}
        onOpenEmptyFolders={handleOpenEmptyFolders}
      />

      {offlineMounts.length > 0 && (
        <div className="offline-banner">
          <span>
            <strong>Offline / Unmounted Share:</strong>{' '}
            {offlineMounts.map((m) => m.mount_root).join(', ')} — cached inventory and recommendations remain safe &amp; browsable; disk writes are paused until remounted.
          </span>
          <button className="btn" onClick={handleProbeMounts}>
            Re-check Share
          </button>
        </div>
      )}

      {(syncing || scanProgress?.active) && scanProgress && (
        <div
          className="offline-banner"
          style={{
            background: 'rgba(46, 196, 182, 0.14)',
            borderColor: 'rgba(46, 196, 182, 0.4)',
            color: '#a7f3d0',
          }}
        >
          <div style={{ flex: 1 }}>
            <div style={{ display: 'flex', justifyContent: 'space-between', marginBottom: 4 }}>
              <strong>
                {scanProgress.message || 'Scanning…'}
              </strong>
              <span>
                {scanProgress.discovered_files > 0
                  ? `${Math.round((scanProgress.processed_files / scanProgress.discovered_files) * 100)}%`
                  : ''}
              </span>
            </div>
            {scanProgress.discovered_files > 0 && (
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
                    width: `${Math.min(100, Math.round((scanProgress.processed_files / scanProgress.discovered_files) * 100))}%`,
                    background: 'var(--accent)',
                    transition: 'width 0.25s ease',
                  }}
                />
              </div>
            )}
            {scanProgress.current_path && (
              <div className="muted" style={{ fontSize: 10.5, marginTop: 4 }}>
                <code>{scanProgress.current_path}</code>
              </div>
            )}
          </div>
        </div>
      )}

      {banner && (
        <div
          className="offline-banner"
          style={{
            background: 'var(--accent-dim)',
            borderColor: 'rgba(46,196,182,0.35)',
            color: '#a7f3d0',
          }}
        >
          <span>{banner}</span>
          <button className="btn" onClick={() => setBanner(null)}>
            Dismiss
          </button>
        </div>
      )}

      <nav className="nav-tabs">
        <button
          className={`nav-tab ${tab === 'artists' ? 'active' : ''}`}
          onClick={() => setTab('artists')}
        >
          Artist Containers ({artistProposals.length})
        </button>
        <button
          className={`nav-tab ${tab === 'consolidation' ? 'active' : ''}`}
          onClick={() => setTab('consolidation')}
        >
          Format Variants &amp; Splits ({formatVariants.length + splitReleases.length})
        </button>
        <button
          className={`nav-tab ${tab === 'coherence' ? 'active' : ''}`}
          onClick={() => setTab('coherence')}
        >
          Collection Coherence &amp; OST Audit ({coherenceProposals.length})
        </button>
        <button
          className={`nav-tab ${tab === 'artwork' ? 'active' : ''}`}
          onClick={() => setTab('artwork')}
        >
          Collections &amp; Artwork
          {artworkIssuesCount !== null ? ` (${artworkIssuesCount})` : ''}
        </button>
        <button
          className={`nav-tab ${tab === 'editor' ? 'active' : ''}`}
          onClick={() => setTab('editor')}
        >
          Library &amp; Tag/Art Editor
        </button>
      </nav>

      <div className="workspace-body">
        <main className="main-pane">
          {tab === 'artists' && (
            <ArtistContainersView
              proposals={artistProposals}
              loading={loadingArtists}
              onRefresh={refreshScans}
              onStage={handleStage}
              onDismiss={handleDismiss}
            />
          )}
          {tab === 'consolidation' && (
            <ConsolidationView
              formatVariants={formatVariants}
              splitReleases={splitReleases}
              loading={loadingConsol}
              onRefresh={refreshScans}
              onRescanLibrary={handleSyncSnapshot}
              onStage={handleStage}
              onDismiss={handleDismiss}
            />
          )}
          {tab === 'coherence' && (
            <CollectionCoherenceView
              proposals={coherenceProposals}
              loading={loadingCoherence}
              onRefresh={refreshScans}
              onStage={handleStage}
              onDismiss={handleDismiss}
              onOpenEmptyFolders={handleOpenEmptyFolders}
            />
          )}
          {tab === 'artwork' && (
            <CollectionsWorkbenchView
              onStage={handleStage}
              refreshToken={catalogRefreshToken}
              onCountsLoaded={setArtworkIssuesCount}
            />
          )}
          {tab === 'editor' && <LibraryEditorView onStage={handleStage} />}
        </main>

        <StagingPanel
          staged={staged}
          preflight={preflight}
          journals={journals}
          applying={applying}
          applyProgress={applyProgress}
          onPreflight={handlePreflight}
          onApply={handleApply}
          onRemoveItem={async (id) => {
            await deleteStagedOperation(id);
            await refreshAll();
          }}
          onClearAll={async () => {
            await clearStagedOperations();
            setPreflight(null);
            await refreshAll();
          }}
          onUndoJournal={handleUndo}
        />
      </div>

      {emptyModalOpen && (
        <div
          style={{
            position: 'fixed',
            inset: 0,
            background: 'rgba(0, 0, 0, 0.72)',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
            zIndex: 9999,
            padding: 24,
          }}
        >
          <div
            className="card"
            style={{
              width: '100%',
              maxWidth: 780,
              maxHeight: '82vh',
              display: 'flex',
              flexDirection: 'column',
              margin: 0,
              border: '1px solid rgba(46, 196, 182, 0.45)',
            }}
          >
            <div className="card-header">
              <div>
                <h2 style={{ margin: 0, fontSize: 16 }}>
                  Empty &amp; Junk-Only Folder Auditor ({emptyFolders.length})
                </h2>
                <p className="muted" style={{ margin: '4px 0 0', fontSize: 12 }}>
                  Lists directories on your active library mount that contain{' '}
                  <strong>zero audio files</strong> and <strong>zero non-junk files</strong> (only{' '}
                  <code>.DS_Store</code>, <code>._*</code>, <code>Thumbs.db</code>, or empty
                  subfolders). Audio files are never deleted.
                </p>
              </div>
              <button className="btn" onClick={() => setEmptyModalOpen(false)}>
                Close
              </button>
            </div>

            <div className="row-gap" style={{ marginBottom: 10, justifyContent: 'space-between' }}>
              <div className="row-gap">
                <button
                  className="btn"
                  onClick={() =>
                    setSelectedEmptyPaths(new Set(emptyFolders.map((f) => f.path)))
                  }
                >
                  Select All ({emptyFolders.length})
                </button>
                <button className="btn" onClick={() => setSelectedEmptyPaths(new Set())}>
                  Clear Selection
                </button>
                <button
                  className="btn"
                  onClick={() => void handleOpenEmptyFolders()}
                  disabled={loadingEmptyFolders}
                >
                  {loadingEmptyFolders ? 'Scanning…' : 'Rescan Empty Folders'}
                </button>
              </div>

              <button
                className="btn primary"
                disabled={deletingEmptyFolders || selectedEmptyPaths.size === 0}
                onClick={() => void handleDeleteSelectedEmptyFolders()}
              >
                {deletingEmptyFolders
                  ? 'Deleting…'
                  : `Delete Selected Empty Folders (${selectedEmptyPaths.size})`}
              </button>
            </div>

            <div style={{ overflowY: 'auto', flex: 1, paddingRight: 4 }}>
              {loadingEmptyFolders ? (
                <div className="muted" style={{ padding: 16 }}>
                  Scanning library mount for empty / junk-only directories…
                </div>
              ) : emptyFolders.length === 0 ? (
                <div className="muted" style={{ padding: 16 }}>
                  No empty or junk-only directories found on disk. Your library folder hierarchy is clean!
                </div>
              ) : (
                emptyFolders.map((ef) => {
                  const checked = selectedEmptyPaths.has(ef.path);
                  return (
                    <div
                      key={ef.path}
                      className="diff-box"
                      style={{
                        display: 'flex',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        gap: 8,
                        marginBottom: 6,
                      }}
                    >
                      <label
                        style={{
                          display: 'flex',
                          alignItems: 'center',
                          gap: 8,
                          flex: 1,
                          minWidth: 0,
                          cursor: 'pointer',
                        }}
                      >
                        <input
                          type="checkbox"
                          checked={checked}
                          onChange={(e) => {
                            const next = new Set(selectedEmptyPaths);
                            if (e.target.checked) next.add(ef.path);
                            else next.delete(ef.path);
                            setSelectedEmptyPaths(next);
                          }}
                        />
                        <code style={{ fontSize: 11.5, wordBreak: 'break-all' }}>{ef.path}</code>
                      </label>
                      <div className="row-gap">
                        {ef.junk_file_count > 0 && (
                          <span className="pill warn" style={{ fontSize: 10 }}>
                            {ef.junk_file_count} OS junk file(s)
                          </span>
                        )}
                        <button
                          className="btn"
                          style={{ fontSize: 10.5, padding: '2px 8px' }}
                          onClick={() => void revealPathInOs(ef.path)}
                        >
                          Reveal
                        </button>
                      </div>
                    </div>
                  );
                })
              )}
            </div>
          </div>
        </div>
      )}
    </div>
  );
};
