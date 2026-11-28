import React, { useState } from 'react';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { MountStateRecord, saveApiKeys, StatusResponse } from '../api';

interface TopBarProps {
  status: StatusResponse | null;
  syncing: boolean;
  onSyncSnapshot: () => void;
  onScanFolder: (path: string) => void;
  onProbeMounts: () => void;
  onOpenEmptyFolders: () => void;
  onInspectNowPlaying?: (uri: string) => void;
}

function mountBadgeClass(health: MountStateRecord['health']): string {
  switch (health) {
    case 'online_local':
    case 'online_network':
      return 'pill ok';
    case 'degraded_slow':
      return 'pill warn';
    case 'offline_unmounted':
      return 'pill danger';
  }
}

export const TopBar: React.FC<TopBarProps> = ({
  status,
  syncing,
  onSyncSnapshot,
  onScanFolder,
  onProbeMounts,
  onOpenEmptyFolders,
  onInspectNowPlaying,
}) => {
  const [keysModalOpen, setKeysModalOpen] = useState(false);
  const [discogsInput, setDiscogsInput] = useState('');
  const [acoustidInput, setAcoustidInput] = useState('');
  const [steamgriddbInput, setSteamgriddbInput] = useState('');
  const [savingKeys, setSavingKeys] = useState(false);
  const [keysFeedback, setKeysFeedback] = useState<string | null>(null);

  const imp = status?.imp;
  const syncDelta =
    imp && imp.cache_health.total_tracks > (status?.cached_tracks ?? 0)
      ? imp.cache_health.total_tracks - (status?.cached_tracks ?? 0)
      : 0;
  const loadedOrPlayingUri = imp?.current_track_uri ?? imp?.active_playing_uri ?? null;
  const activeLocalUri =
    loadedOrPlayingUri && loadedOrPlayingUri.startsWith('file://')
      ? loadedOrPlayingUri
      : null;
  const impLabel =
    imp?.mode === 'v2'
      ? `Imp Connected (v2 · ${imp.imp_version ?? '1.1.2+'})`
      : imp?.mode === 'v1'
        ? `Imp Connected (v1 · ${imp.imp_version ?? '1.1.1'})`
        : 'Imp Offline (Limited Mode)';

  const impClass =
    imp?.mode === 'v2' ? 'pill ok' : imp?.mode === 'v1' ? 'pill accent' : 'pill warn';

  const handleChooseFolder = async () => {
    try {
      const selected = await openDialog({ directory: true, multiple: false });
      if (typeof selected === 'string' && selected.trim()) {
        onScanFolder(selected);
      }
    } catch {
      const typed = window.prompt('Enter folder path to scan into Imp Librarian:');
      if (typed && typed.trim()) {
        onScanFolder(typed.trim());
      }
    }
  };

  const handleSaveApiKeys = async () => {
    setSavingKeys(true);
    setKeysFeedback(null);
    try {
      const payload: {
        discogs_token?: string;
        acoustid_api_key?: string;
        steamgriddb_api_key?: string;
      } = {};
      if (discogsInput.trim()) payload.discogs_token = discogsInput.trim();
      if (acoustidInput.trim()) payload.acoustid_api_key = acoustidInput.trim();
      if (steamgriddbInput.trim()) payload.steamgriddb_api_key = steamgriddbInput.trim();
      const res = await saveApiKeys(payload);
      if (res.ok) {
        setKeysFeedback(
          `Saved locally. Discogs: ${res.discogs_configured ? 'Active (60 req/min)' : 'MusicBrainz Fallback (1 req/sec)'} · AcoustID: ${res.acoustid_configured ? 'Active' : 'Not configured'} · SteamGridDB: ${res.steamgriddb_configured ? 'Active' : 'Not configured'}`,
        );
        setDiscogsInput('');
        setAcoustidInput('');
        setSteamgriddbInput('');
        onProbeMounts();
      } else {
        setKeysFeedback(res.error || 'Failed to save API keys');
      }
    } catch (e) {
      setKeysFeedback(e instanceof Error ? e.message : 'Failed to save API keys');
    } finally {
      setSavingKeys(false);
    }
  };

  return (
    <>
      <header className="topbar">
        <div className="brand">
          <img
            src="/brock-lee-catalog-burst.png"
            alt="Brock Lee Mascot"
            style={{
              width: 34,
              height: 34,
              borderRadius: 8,
              objectFit: 'cover',
              border: '1px solid rgba(46, 196, 182, 0.45)',
            }}
          />
          <span className="brand-title">Imp Librarian</span>
          <span className={impClass}>{impLabel}</span>
          {imp?.auth.apple_configured && (
            <span className={`pill ${imp.auth.apple_expired ? 'danger' : 'ok'}`}>
              Apple Auth {imp.auth.apple_expired ? 'Expired' : 'Ready'}
            </span>
          )}
          {status && (
            <span className="pill">
              {status.cached_tracks.toLocaleString()} cached tracks
            </span>
          )}
          {imp && imp.cache_health.total_tracks > 0 && (
            <span className="pill">
              Missing Art: {imp.cache_health.missing_art_count} · Lyrics: {imp.cache_health.has_lyrics_count} · Factoids: {imp.cache_health.has_factoids_count}
            </span>
          )}
        </div>

        <div className="pill-row">
          {status?.mounts.map((m) => (
            <span key={m.mount_root} className={mountBadgeClass(m.health)} title={m.mount_root}>
              {m.label || m.mount_root} ({m.health.replace('_', ' ')})
            </span>
          ))}
          <button
            className="btn"
            onClick={() => {
              setKeysFeedback(null);
              setKeysModalOpen(true);
            }}
            title="Configure optional Discogs Personal Access Token & AcoustID API Key (stored strictly on local SSD)"
          >
            API Keys ({status?.discogs_configured ? 'Discogs+MB' : 'MB 1 req/s'})
          </button>
          <button className="btn" onClick={onOpenEmptyFolders} disabled={syncing} title="Scan and clean up empty or .DS_Store-only folders">
            Clean Empty Folders
          </button>
          <button className="btn" onClick={onProbeMounts} disabled={syncing}>
            Check Mounts
          </button>
          <button className="btn" onClick={handleChooseFolder} disabled={syncing}>
            Add / Scan Folder
          </button>
          {activeLocalUri && onInspectNowPlaying && (
            <button
              className="btn"
              style={{
                borderColor: 'rgba(46, 196, 182, 0.5)',
                color: '#5eead4',
                background: 'rgba(46, 196, 182, 0.12)',
              }}
              title={`Inspect track currently playing in Imp:\n${decodeURIComponent(activeLocalUri.replace(/^file:\/\//, ''))}`}
              onClick={() => onInspectNowPlaying(activeLocalUri)}
            >
              Inspect Now Playing
            </button>
          )}
          <button
            className="btn primary"
            onClick={onSyncSnapshot}
            disabled={syncing}
            title={
              syncDelta > 0
                ? `Imp reports ~${syncDelta.toLocaleString()} more track(s) than librarian.db — click to sync`
                : 'Rescan mounts and sync snapshot from Imp'
            }
          >
            {syncing
              ? 'Syncing…'
              : syncDelta > 0
                ? `Rescan / Sync Snapshot (+${syncDelta.toLocaleString()})`
                : 'Rescan / Sync Snapshot'}
          </button>
        </div>
      </header>

      {keysModalOpen && (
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
              maxWidth: 560,
              margin: 0,
              border: '1px solid rgba(46, 196, 182, 0.45)',
            }}
          >
            <div className="card-header">
              <div>
                <h2 style={{ margin: 0, fontSize: 16 }}>API Keys &amp; Rate-Limit Settings</h2>
                <p className="muted" style={{ margin: '4px 0 0', fontSize: 12 }}>
                  Saved strictly on your local SSD (<code>api_keys.json</code>) or read from your local{' '}
                  <code>.env</code> — never committed to git or packaged in builds.
                </p>
              </div>
              <button className="btn" onClick={() => setKeysModalOpen(false)}>
                Close
              </button>
            </div>

            <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
              <div className="diff-box">
                <div className="row-gap" style={{ justifyContent: 'space-between', marginBottom: 4 }}>
                  <strong>Discogs Personal Access Token (Optional)</strong>
                  <span className={`pill ${status?.discogs_configured ? 'ok' : 'warn'}`}>
                    {status?.discogs_configured
                      ? 'Configured (60 req/min)'
                      : 'Not Set — Using MusicBrainz (1 req/sec)'}
                  </span>
                </div>
                <div className="muted" style={{ fontSize: 11, marginBottom: 6 }}>
                  With a token, Imp Librarian searches Discogs (60 req/min) alongside MusicBrainz.
                  Without a token, catalog lookups and Deep Scan automatically fall back to MusicBrainz
                  at its 1 req/sec rate limit (plus direct Discogs release IDs at 25 req/min).
                </div>
                <input
                  className="input"
                  type="password"
                  style={{ width: '100%' }}
                  placeholder={
                    status?.discogs_configured
                      ? 'Discogs token is active — enter a new token to replace…'
                      : 'Paste DISCOGS_TOKEN (from discogs.com/settings/developers)…'
                  }
                  value={discogsInput}
                  onChange={(e) => setDiscogsInput(e.target.value)}
                />
              </div>

              <div className="diff-box">
                <div className="row-gap" style={{ justifyContent: 'space-between', marginBottom: 4 }}>
                  <strong>AcoustID Client API Key (For Chromaprint Audio Fingerprinting)</strong>
                  <span className={`pill ${status?.acoustid_configured ? 'ok' : 'warn'}`}>
                    {status?.acoustid_configured
                      ? 'Configured (≤ 2.7 req/sec)'
                      : 'Not Set — Filename/Folder Fallback Only'}
                  </span>
                </div>
                <div className="muted" style={{ fontSize: 11, marginBottom: 6 }}>
                  Required only for acoustic fingerprint lookups against <code>api.acoustid.org</code>{' '}
                  (paced at 360 ms / &le; 2.7 req/sec). Free to register at{' '}
                  <code>acoustid.org/api-key</code>.
                </div>
                <input
                  className="input"
                  type="password"
                  style={{ width: '100%' }}
                  placeholder={
                    status?.acoustid_configured
                      ? 'AcoustID key is active — enter a new key to replace…'
                      : 'Paste ACOUSTID_API_KEY (from acoustid.org/api-key)…'
                  }
                  value={acoustidInput}
                  onChange={(e) => setAcoustidInput(e.target.value)}
                />
              </div>

              <div className="diff-box">
                <div className="row-gap" style={{ justifyContent: 'space-between', marginBottom: 4 }}>
                  <strong>SteamGridDB API Key (Optional — Game Rips &amp; VGM Covers)</strong>
                  <span className={`pill ${status?.steamgriddb_configured ? 'ok' : 'warn'}`}>
                    {status?.steamgriddb_configured ? 'Configured' : 'Not Set — Optional'}
                  </span>
                </div>
                <div className="muted" style={{ fontSize: 11, marginBottom: 6 }}>
                  Enables square game icons &amp; high-res square grids from SteamGridDB for unreleased
                  game rips. Free API key at <code>steamgriddb.com/profile/preferences/api</code>.
                </div>
                <input
                  className="input"
                  type="password"
                  style={{ width: '100%' }}
                  placeholder={
                    status?.steamgriddb_configured
                      ? 'SteamGridDB key is active — enter a new key to replace…'
                      : 'Paste STEAMGRIDDB_API_KEY…'
                  }
                  value={steamgriddbInput}
                  onChange={(e) => setSteamgriddbInput(e.target.value)}
                />
              </div>

              {keysFeedback && (
                <div className="diff-box" style={{ color: '#a7f3d0', fontSize: 11.5 }}>
                  {keysFeedback}
                </div>
              )}

              <div className="row-gap" style={{ justifyContent: 'flex-end' }}>
                <button
                  className="btn primary"
                  disabled={
                    savingKeys ||
                    (!discogsInput.trim() && !acoustidInput.trim() && !steamgriddbInput.trim())
                  }
                  onClick={() => void handleSaveApiKeys()}
                >
                  {savingKeys ? 'Saving…' : 'Save API Keys Locally'}
                </button>
              </div>
            </div>
          </div>
        </div>
      )}
    </>
  );
};
