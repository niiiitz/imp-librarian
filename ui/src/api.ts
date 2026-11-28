import { invoke } from '@tauri-apps/api/core';

let cachedBaseUrl: string | null = null;

export async function getApiBaseUrl(): Promise<string> {
  if (cachedBaseUrl) return cachedBaseUrl;
  try {
    const url = await invoke<string>('get_api_base_url');
    if (url && url.startsWith('http')) {
      cachedBaseUrl = url.replace(/\/$/, '');
      return cachedBaseUrl;
    }
  } catch {
    // Running outside Tauri (e.g. vite dev browser) -> fallback to local server port
  }
  cachedBaseUrl = 'http://127.0.0.1:18899';
  return cachedBaseUrl;
}

async function apiFetch<T>(path: string, init?: RequestInit): Promise<T> {
  const base = await getApiBaseUrl();
  const res = await fetch(`${base}${path}`, {
    headers: { 'Content-Type': 'application/json', ...(init?.headers ?? {}) },
    ...init,
  });
  const text = await res.text();
  let json: Record<string, unknown> | null = null;
  try {
    json = text ? (JSON.parse(text) as Record<string, unknown>) : null;
  } catch {
    throw new Error(`HTTP ${res.status}: ${text.slice(0, 200) || res.statusText}`);
  }
  if (!res.ok || (json && json.ok === false && typeof json.error === 'string')) {
    const errMsg = typeof json?.error === 'string' ? json.error : `HTTP ${res.status}: ${res.statusText}`;
    throw new Error(errMsg);
  }
  return json as T;
}

export type BridgeMode = 'v2' | 'v1' | 'offline_limited';

export interface MountStateRecord {
  mount_root: string;
  label: string;
  mount_kind: string;
  health: 'online_local' | 'online_network' | 'offline_unmounted' | 'degraded_slow';
  fs_type: string;
  st_dev: number | null;
  is_network: boolean;
  circuit_tripped: boolean;
  last_checked_at: number;
  last_online_at: number | null;
}

export interface ImpConnectionStatus {
  mode: BridgeMode;
  imp_reachable: boolean;
  imp_version: string | null;
  base_url: string;
  active_playing_uri: string | null;
  current_track_uri?: string | null;
  cache_health: {
    total_albums: number;
    total_tracks: number;
    missing_art_count: number;
    has_lyrics_count: number;
    has_synced_lyrics_count: number;
    has_factoids_count: number;
    cached_shelves_count: number;
    source: string;
  };
  auth: {
    apple_configured: boolean;
    apple_has_user_token: boolean;
    apple_has_dev_token: boolean;
    apple_expired: boolean;
    soundcloud_configured: boolean;
    soundcloud_username: string | null;
  };
}

export interface ScanProgressSnapshot {
  active: boolean;
  phase: string;
  mount_root: string;
  discovered_files: number;
  processed_files: number;
  reused_cached_files: number;
  probed_smb_files: number;
  current_path: string;
  message: string;
}

export interface IdentityReleaseCandidate {
  title: string;
  artist: string;
  album: string;
  album_artist: string;
  track_number: number | null;
  track_total: number | null;
  disc_number: number | null;
  year: number | null;
  isrc: string | null;
  mb_recording_id: string;
  mb_release_id: string | null;
  release_kind: string;
  acoustid_score: number;
  owned_tracks_on_release: number;
  contextual_score: number;
  signals: string[];
  english_album?: string | null;
  english_artist?: string | null;
}

export interface TrackIdentityReport {
  path: string;
  duration_sec: number;
  fingerprint_short_hash: string;
  acoustid_key_configured: boolean;
  isrcs: string[];
  candidates: IdentityReleaseCandidate[];
  note: string | null;
}

export interface BatchTrackIdentityItem {
  uri: string;
  path: string;
  mount_root: string;
  codec: string;
  current_title: string;
  current_artist: string;
  current_album: string;
  status: 'matched' | 'cached' | 'no_match' | 'error' | string;
  duration_sec: number;
  fingerprint_short_hash: string;
  isrcs: string[];
  candidates: IdentityReleaseCandidate[];
  note: string | null;
}

export interface BatchIdentifyProgress {
  active: boolean;
  cancelled: boolean;
  mode: string;
  total_tracks: number;
  processed_tracks: number;
  cached_hits: number;
  matched_count: number;
  unmatched_count: number;
  error_count: number;
  current_path: string;
  message: string;
  results: BatchTrackIdentityItem[];
}

export interface StatusResponse {
  ok: boolean;
  imp: ImpConnectionStatus;
  cached_tracks: number;
  mounts: MountStateRecord[];
  staged_count: number;
  scan_progress?: ScanProgressSnapshot;
  discogs_configured?: boolean;
  acoustid_configured?: boolean;
  steamgriddb_configured?: boolean;
}

export interface ApiKeysStatusResponse {
  ok: boolean;
  discogs_configured: boolean;
  acoustid_configured: boolean;
  steamgriddb_configured?: boolean;
  has_saved_discogs_token: boolean;
  has_saved_acoustid_key: boolean;
  has_saved_steamgriddb_key?: boolean;
}

export interface LocalTrackRecord {
  uri: string;
  path: string;
  mount_root: string;
  album_id: string | null;
  title: string;
  artists_json: string;
  album_title: string;
  album_artist: string | null;
  release_year: number | null;
  track_number: number | null;
  disc_number: number | null;
  duration_ms: number;
  art_url: string | null;
  art_hash: string | null;
  codec: string;
  file_mtime: number | null;
  file_size: number | null;
  source_origin: string;
}

export interface TagFieldDiff {
  field: string;
  old_value: string;
  new_value: string;
}

export interface TagPatch {
  title?: string;
  artist?: string;
  album?: string;
  album_artist?: string;
  track_number?: number;
  track_total?: number;
  disc_number?: number;
  disc_total?: number;
  year?: number;
  genre?: string;
  isrc?: string;
  artwork_base64?: string;
  artwork_mime?: string;
  artwork_file_path?: string;
  copy_artwork_from_path?: string;
  write_folder_cover?: boolean;
}

export interface StagedOperationInput {
  kind: 'move_rename' | 'artist_container_rebuild' | 'tag_edit' | 'art_embed' | 'steam_copy_migrate';
  mount_root: string;
  old_path: string;
  new_path: string | null;
  tag_patch: TagPatch | null;
  tag_diffs: TagFieldDiff[];
  old_art_summary: string | null;
  new_art_summary: string | null;
  signals: string[];
}

export interface StagedOperationView {
  id: string;
  kind: StagedOperationInput['kind'];
  mount_root: string;
  old_path: string;
  new_path: string | null;
  payload: {
    tag_patch: TagPatch | null;
    tag_diffs: TagFieldDiff[];
    old_art_summary: string | null;
    new_art_summary: string | null;
    signals: string[];
  };
  status: string;
  error_message: string | null;
  created_at: number;
}

export interface ArtistRebuildProposal {
  id: string;
  cluster_key: string;
  mount_root: string;
  canonical_artist: string;
  target_artist_dir: string;
  source_folders: {
    folder_path: string;
    display_name: string;
    track_count: number;
    reason: string;
  }[];
  track_count: number;
  reasons: string[];
  sample_diffs: {
    uri: string;
    old_path: string;
    new_path: string;
    old_album_artist: string | null;
    new_album_artist: string;
  }[];
  all_operations: StagedOperationInput[];
  is_steam_managed: boolean;
}

export interface FormatVariantGroup {
  id: string;
  cluster_key: string;
  mount_root: string;
  artist: string;
  album_title: string;
  overlap_ratio: number;
  is_steam_managed: boolean;
  recommendation: string;
  folders: {
    folder_path: string;
    parent_dir: string;
    codec_summary: string;
    track_count: number;
    total_bytes: number;
  }[];
  separate_format_operations: StagedOperationInput[];
}

export interface SplitReleaseGroup {
  id: string;
  cluster_key: string;
  mount_root: string;
  artist: string;
  album_title: string;
  target_dir: string;
  badge: string;
  source_dirs: string[];
  track_count: number;
  is_steam_managed: boolean;
  operations: StagedOperationInput[];
  ost_target_dir?: string | null;
  ost_operations?: StagedOperationInput[];
  top_level_target_dir?: string | null;
  top_level_operations?: StagedOperationInput[];
}

export interface CollectionTrackDiscrepancy {
  path: string;
  title: string;
  issues: string[];
}

export interface CollectionCoherenceProposal {
  id: string;
  cluster_key: string;
  mount_root: string;
  canonical_album: string;
  canonical_album_artist: string;
  english_album_hint?: string | null;
  english_artist_hint?: string | null;
  is_ost_or_compilation: boolean;
  consensus_year: number | null;
  total_tracks: number;
  tracks_needing_update: number;
  missing_album_artist_count: number;
  mismatched_album_artist_count: number;
  missing_year_count: number;
  missing_track_number_count: number;
  missing_disc_number_count: number;
  missing_artwork_count: number;
  has_artwork_donor: boolean;
  distinct_directories: number;
  summary_line: string;
  sample_discrepancies: CollectionTrackDiscrepancy[];
  align_metadata_operations: StagedOperationInput[];
  align_and_consolidate_top_level_operations: StagedOperationInput[];
  align_and_consolidate_english_operations?: StagedOperationInput[];
}

export interface TrackTagSnapshot {
  path: string;
  title: string | null;
  artist: string | null;
  album: string | null;
  album_artist: string | null;
  composer?: string | null;
  track_number: number | null;
  track_total: number | null;
  disc_number: number | null;
  disc_total: number | null;
  year: number | null;
  genre: string | null;
  isrc: string | null;
  has_artwork: boolean;
  art_mime: string | null;
  art_bytes_len: number;
  art_hash: string | null;
  art_preview_data_url: string | null;
  codec: string;
  bitrate_kbps: number | null;
  sample_rate_hz: number | null;
  duration_ms: number;
}

export interface CatalogReleaseSummary {
  provider: 'discogs' | 'musicbrainz';
  release_id: string;
  title: string;
  album_artist: string;
  english_title?: string | null;
  english_artist?: string | null;
  year: number | null;
  country: string | null;
  label: string | null;
  format: string | null;
  genre: string | null;
  track_count: number | null;
  thumb_url: string | null;
  cover_url: string | null;
  web_url: string;
}

export interface CatalogReleaseTrack {
  position: string;
  disc_number: number | null;
  track_number: number | null;
  title: string;
  artist: string | null;
  composer: string | null;
  duration_sec: number | null;
}

export interface CatalogReleaseDetail {
  summary: CatalogReleaseSummary;
  tracks: CatalogReleaseTrack[];
  cover_data_url: string | null;
  cover_mime: string | null;
}

export interface ReleaseEnrichmentPreview {
  release: CatalogReleaseDetail;
  matched_track_count: number;
  total_local_tracks: number;
  align_tags_only_operations: StagedOperationInput[];
  align_and_consolidate_operations: StagedOperationInput[];
  english_title?: string | null;
  english_artist?: string | null;
  align_and_consolidate_english_operations?: StagedOperationInput[];
}

export interface DeepCatalogMatchedTrack {
  path: string;
  title: string;
  current_album: string;
  current_track_number: number | null;
  catalog_track_number: number | null;
  catalog_disc_number: number | null;
  catalog_title: string;
  is_from_other_folder: boolean;
}

export interface DeepCatalogRecommendation {
  id: string;
  kind: 'compilation_consolidation' | 'studio_album_reassociation' | 'misplaced_track_in_album';
  artist: string;
  target_album: string;
  provider: string;
  release_id: string;
  release_year: number | null;
  release_web_url: string;
  cover_data_url: string | null;
  catalog_total_tracks: number;
  already_in_target_count: number;
  absorbed_from_other_folders_count: number;
  final_owned_count: number;
  source_albums_absorbed: string[];
  summary_headline: string;
  explanation: string;
  matched_tracks: DeepCatalogMatchedTrack[];
  operations: StagedOperationInput[];
}

export interface DeepCatalogScanSummary {
  query?: string | null;
  matched_tracks: number;
  matched_artists: number;
  matched_albums: number;
  single_folder_cohesive_albums: number;
  sample_matched_albums: string[];
  note: string;
}

export interface FocusTrackRequest {
  seq: number;
  target_tab: 'editor' | 'artwork' | string;
  track: LocalTrackRecord;
}

export interface DeepCatalogScanProgress {
  active: boolean;
  total_artists: number;
  processed_artists: number;
  current_artist: string;
  message: string;
  recommendations: DeepCatalogRecommendation[];
  summary?: DeepCatalogScanSummary | null;
}

export interface EmptyDirectoryEntry {
  path: string;
  mount_root: string;
  junk_file_count: number;
}

export interface ArtworkVariantInfo {
  canonical_hash: string;
  raw_hash: string;
  track_count: number;
  sample_track_path: string;
  sample_track_title: string;
  is_majority: boolean;
}

export interface CollectionCatalogItem {
  id: string;
  mount_root: string;
  dir_path: string;
  relative_dir: string;
  album_title: string;
  album_artist: string;
  release_year: number | null;
  year_status: 'missing' | 'partial' | 'mixed' | 'ok' | string;
  missing_year_count: number;
  distinct_years: number[];
  year_outlier_track_paths: string[];
  track_count: number;
  codecs: string[];
  art_status: 'missing' | 'partial' | 'mixed' | 'ok' | string;
  missing_art_count: number;
  distinct_art_count: number;
  majority_art_hash: string | null;
  majority_canonical_hash: string | null;
  majority_sample_path: string | null;
  art_variants: ArtworkVariantInfo[];
  track_paths: string[];
  outlier_track_paths: string[];
}

export interface CollectionsCatalogReport {
  total_collections: number;
  missing_art_collections: number;
  partial_art_collections: number;
  mixed_art_collections: number;
  ok_collections: number;
  missing_year_collections: number;
  partial_year_collections: number;
  mixed_year_collections: number;
  ok_year_collections: number;
  png_time_false_positives_filtered: number;
  filtered_total: number;
  collections: CollectionCatalogItem[];
}

export interface BatchYearMatch {
  collection_id: string;
  mount_root: string;
  dir_path: string;
  relative_dir: string;
  album_title: string;
  album_artist: string;
  track_count: number;
  track_paths: string[];
  matched_year: number;
  matched_title: string;
  matched_artist: string;
  provider: string;
  provider_label: string;
  confidence: number;
  high_confidence: boolean;
}

export interface BatchYearLookupProgress {
  active: boolean;
  total_collections: number;
  processed_collections: number;
  matched_count: number;
  high_confidence_count: number;
  current_album: string;
  message: string;
  matches: BatchYearMatch[];
}

export interface CollectionsCatalogResponse {
  ok: boolean;
  report: CollectionsCatalogReport;
  error?: string;
}

export interface FetchRemoteCoverResponse {
  ok: boolean;
  mime: string;
  data_url: string;
  byte_len: number;
  staged_art_path?: string;
  error?: string;
}

export interface CoverArtCandidate {
  provider:
    | 'itunes_us'
    | 'itunes_jp'
    | 'deezer'
    | 'internet_archive'
    | 'steamgriddb'
    | 'discogs'
    | 'musicbrainz'
    | string;
  provider_label: string;
  id: string;
  title: string;
  artist: string;
  year: number | null;
  thumb_url: string;
  cover_url: string;
  resolution_hint: string | null;
  web_url: string | null;
}

export interface MultiSourceCoverSearchResult {
  candidates: CoverArtCandidate[];
  sources_queried: string[];
  steamgriddb_configured: boolean;
  discogs_authenticated: boolean;
  vgmdb_search_url: string;
}

export interface PreflightReport {
  total_staged: number;
  ready_count: number;
  blocked_count: number;
  active_playback_conflicts: number;
  offline_mount_blocks: number;
  steam_guard_blocks: number;
  issues: {
    operation_id: string;
    severity: string;
    code: string;
    message: string;
  }[];
}

export interface ApplyBatchReport {
  journal_id: string | null;
  applied_count: number;
  skipped_playback_count: number;
  paused_mount_lost_count: number;
  circuit_breaker_tripped: boolean;
  imp_sync_status: string;
  errors: string[];
}

export interface ApplyProgressSnapshot {
  active: boolean;
  total_ops: number;
  processed_ops: number;
  succeeded_ops: number;
  failed_ops: number;
  current_path: string;
  message: string;
}

export interface UndoJournalSummaryRow {
  journal_id: string;
  label: string;
  created_at: number;
  entry_count: number;
  journal_path: string;
  undone_at: number | null;
}

export const fetchStatus = () => apiFetch<StatusResponse>('/api/status');
export const fetchApiKeysStatus = () => apiFetch<ApiKeysStatusResponse>('/api/settings/api-keys');
export const saveApiKeys = (params: {
  discogs_token?: string;
  acoustid_api_key?: string;
  steamgriddb_api_key?: string;
}) =>
  apiFetch<{
    ok: boolean;
    discogs_configured: boolean;
    acoustid_configured: boolean;
    steamgriddb_configured?: boolean;
    error?: string;
  }>('/api/settings/api-keys', {
    method: 'POST',
    body: JSON.stringify(params),
  });
export const syncSnapshot = () =>
  apiFetch<{ ok: boolean; report: { tracks_synced: number; offline_mounts_preserved: string[] } }>(
    '/api/sync/snapshot',
    { method: 'POST' },
  );
export const scanFolder = (path: string) =>
  apiFetch<{ ok: boolean; tracks_scanned: number }>('/api/scan/folder', {
    method: 'POST',
    body: JSON.stringify({ path }),
  });
export const probeMounts = () =>
  apiFetch<{ ok: boolean; mounts: MountStateRecord[] }>('/api/mounts/probe', { method: 'POST' });

export const fetchInventory = (params: { search?: string; mount_root?: string; limit?: number; offset?: number }) => {
  const qs = new URLSearchParams();
  if (params.search) qs.set('search', params.search);
  if (params.mount_root) qs.set('mount_root', params.mount_root);
  if (params.limit != null) qs.set('limit', String(params.limit));
  if (params.offset != null) qs.set('offset', String(params.offset));
  return apiFetch<{ ok: boolean; total: number; tracks: LocalTrackRecord[] }>(`/api/inventory?${qs}`);
};

export const scanArtistContainers = () =>
  apiFetch<{ ok: boolean; proposals: ArtistRebuildProposal[] }>('/api/artist-containers/scan');

export const scanConsolidation = () =>
  apiFetch<{
    ok: boolean;
    report: { format_variants: FormatVariantGroup[]; split_releases: SplitReleaseGroup[] };
  }>('/api/consolidation/scan');

export const scanCollectionCoherence = () =>
  apiFetch<{ ok: boolean; proposals: CollectionCoherenceProposal[] }>('/api/collections/audit');

export const fetchCollectionsCatalog = (params: {
  filter?: string;
  search?: string;
  sort?: string;
  limit?: number;
  offset?: number;
}) => {
  const qs = new URLSearchParams();
  if (params.filter) qs.set('filter', params.filter);
  if (params.search) qs.set('search', params.search);
  if (params.sort) qs.set('sort', params.sort);
  if (params.limit != null) qs.set('limit', String(params.limit));
  if (params.offset != null) qs.set('offset', String(params.offset));
  return apiFetch<CollectionsCatalogResponse>(`/api/collections/catalog?${qs}`);
};

export function getCollectionArtUrl(
  baseUrl: string,
  hash?: string | null,
  path?: string | null,
): string | null {
  if (!hash && !path) return null;
  const qs = new URLSearchParams();
  if (hash) qs.set('hash', hash);
  if (path) qs.set('path', path);
  return `${baseUrl}/api/collections/art?${qs}`;
}

export const fetchRemoteCoverImage = (url: string) =>
  apiFetch<FetchRemoteCoverResponse>('/api/collections/fetch-image', {
    method: 'POST',
    body: JSON.stringify({ url }),
  });

export const stageLocalCoverImage = (data_url: string, mime?: string) =>
  apiFetch<FetchRemoteCoverResponse>('/api/collections/stage-image', {
    method: 'POST',
    body: JSON.stringify({ data_url, mime }),
  });

export const searchMultiSourceCovers = (params: {
  query: string;
  artist?: string;
  discogs_token?: string;
}) =>
  apiFetch<{ ok: boolean; result: MultiSourceCoverSearchResult; error?: string }>(
    '/api/collections/search-covers',
    {
      method: 'POST',
      body: JSON.stringify(params),
    },
  );

export const startBatchYearLookup = (params: {
  max_collections?: number;
  search?: string;
  discogs_token?: string;
}) =>
  apiFetch<{ ok: boolean; progress: BatchYearLookupProgress; error?: string }>(
    '/api/collections/year-lookup/start',
    {
      method: 'POST',
      body: JSON.stringify(params),
    },
  );

export const fetchBatchYearLookupStatus = () =>
  apiFetch<{ ok: boolean; progress: BatchYearLookupProgress }>('/api/collections/year-lookup/status');

export const stopBatchYearLookup = () =>
  apiFetch<{ ok: boolean; progress: BatchYearLookupProgress }>('/api/collections/year-lookup/stop', {
    method: 'POST',
  });

export const lookupCollectionReleases = (params: {
  album: string;
  artist?: string;
  discogs_token?: string;
}) =>
  apiFetch<{
    ok: boolean;
    discogs_authenticated: boolean;
    releases: CatalogReleaseSummary[];
    error?: string;
  }>('/api/collections/lookup', {
    method: 'POST',
    body: JSON.stringify(params),
  });

export const previewCollectionRelease = (params: {
  provider: string;
  release_id: string;
  album_title: string;
  mount_root?: string;
  is_ost_top_level?: boolean;
  discogs_token?: string;
}) =>
  apiFetch<{ ok: boolean; preview: ReleaseEnrichmentPreview; error?: string }>(
    '/api/collections/preview-release',
    {
      method: 'POST',
      body: JSON.stringify(params),
    },
  );

export const runDeepCatalogScan = (params: {
  artist_filter?: string;
  max_artists?: number;
  discogs_token?: string;
}) =>
  apiFetch<{
    ok: boolean;
    recommendations: DeepCatalogRecommendation[];
    summary?: DeepCatalogScanSummary | null;
    error?: string;
  }>('/api/collections/deep-scan', {
    method: 'POST',
    body: JSON.stringify(params),
  });

export const startFullLibraryDeepScan = (params: {
  artist_filter?: string;
  max_artists?: number;
  discogs_token?: string;
}) =>
  apiFetch<{ ok: boolean; progress: DeepCatalogScanProgress; error?: string }>(
    '/api/collections/deep-scan/start',
    {
      method: 'POST',
      body: JSON.stringify(params),
    },
  );

export const fetchDeepCatalogScanStatus = () =>
  apiFetch<{ ok: boolean; progress: DeepCatalogScanProgress }>('/api/collections/deep-scan/status');

export const stopFullLibraryDeepScan = () =>
  apiFetch<{ ok: boolean; progress: DeepCatalogScanProgress }>('/api/collections/deep-scan/stop', {
    method: 'POST',
  });

export const importFolderToLibrary = (params: {
  source_path: string;
  target_mount_root?: string;
  stage_move_to_managed_root?: boolean;
}) =>
  apiFetch<{
    ok: boolean;
    tracks_scanned: number;
    managed_root: string;
    staged_count: number;
    error?: string;
  }>('/api/library/import-folder', {
    method: 'POST',
    body: JSON.stringify(params),
  });

export const fetchEmptyFolders = (mount_root?: string) => {
  const qs = mount_root ? `?mount_root=${encodeURIComponent(mount_root)}` : '';
  return apiFetch<{
    ok: boolean;
    mount_root: string;
    empty_folders: EmptyDirectoryEntry[];
    error?: string;
  }>(`/api/fs/empty-folders${qs}`);
};

export const deleteEmptyFolders = (paths: string[]) =>
  apiFetch<{ ok: boolean; removed_count: number; errors: string[] }>(
    '/api/fs/empty-folders/delete',
    {
      method: 'POST',
      body: JSON.stringify({ paths }),
    },
  );

export const recordDecision = (cluster_key: string, decision: 'dismissed' | 'pinned') =>
  apiFetch<{ ok: boolean }>('/api/decisions', {
    method: 'POST',
    body: JSON.stringify({ cluster_key, decision }),
  });

export const fetchTrackTags = (path: string) =>
  apiFetch<{ ok: boolean; tags: TrackTagSnapshot }>(
    `/api/tracks/tags?path=${encodeURIComponent(path)}`,
  );

export const identifyTrack = (path: string, acoustid_api_key?: string) =>
  apiFetch<{ ok: boolean; report: TrackIdentityReport }>('/api/tracks/identify', {
    method: 'POST',
    body: JSON.stringify({ path, acoustid_api_key }),
  });

export const resolveTrackByPath = (path: string) =>
  apiFetch<{ ok: boolean; track: LocalTrackRecord; imported_now: boolean; error?: string }>(
    '/api/tracks/resolve',
    {
      method: 'POST',
      body: JSON.stringify({ path }),
    },
  );

export const fetchPendingFocusTrack = (afterSeq: number) =>
  apiFetch<{ ok: boolean; request: FocusTrackRequest | null }>(
    `/api/focus-track/pending?after_seq=${encodeURIComponent(String(afterSeq))}`,
  );

export const startBatchIdentify = (params: {
  mode: 'selected' | 'unlabeled' | 'unmatched_rescue';
  paths?: string[];
  mount_root?: string;
  fetch_isrc?: boolean;
  force_refresh?: boolean;
}) =>
  apiFetch<{ ok: boolean; progress: BatchIdentifyProgress }>('/api/identity/batch/start', {
    method: 'POST',
    body: JSON.stringify(params),
  });

export const fetchBatchIdentifyStatus = () =>
  apiFetch<{
    ok: boolean;
    progress: BatchIdentifyProgress;
    unlabeled_count: number;
    unmatched_count?: number;
  }>('/api/identity/batch/status');

export const stopBatchIdentify = () =>
  apiFetch<{ ok: boolean; progress: BatchIdentifyProgress }>('/api/identity/batch/stop', {
    method: 'POST',
  });

export const fetchScanProgress = () =>
  apiFetch<{ ok: boolean; progress: ScanProgressSnapshot; cached_tracks: number }>(
    '/api/scan/progress',
  );

export const fetchStaging = () =>
  apiFetch<{ ok: boolean; items: StagedOperationView[] }>('/api/staging');

export const stageOperations = (items: StagedOperationInput[]) =>
  apiFetch<{ ok: boolean; added: number }>('/api/staging/add', {
    method: 'POST',
    body: JSON.stringify({ items }),
  });

export const deleteStagedOperation = (id: string) =>
  apiFetch<{ ok: boolean }>(`/api/staging/${encodeURIComponent(id)}`, { method: 'DELETE' });

export const clearStagedOperations = () =>
  apiFetch<{ ok: boolean }>('/api/staging/clear', { method: 'POST' });

export const runPreflight = () =>
  apiFetch<{ ok: boolean; report: PreflightReport }>('/api/staging/preflight', { method: 'POST' });

export const applyStagedBatch = (label: string) =>
  apiFetch<{ ok: boolean; report: ApplyBatchReport }>('/api/staging/apply', {
    method: 'POST',
    body: JSON.stringify({ label }),
  });

export const fetchApplyProgress = () =>
  apiFetch<{ ok: boolean; progress: ApplyProgressSnapshot }>('/api/staging/apply-progress');

export const fetchJournals = () =>
  apiFetch<{ ok: boolean; journals: UndoJournalSummaryRow[] }>('/api/journals');

export const undoJournal = (id: string) =>
  apiFetch<{ ok: boolean; report: { restored_count: number; errors: string[] } }>(
    `/api/journals/${encodeURIComponent(id)}/undo`,
    { method: 'POST' },
  );

export async function getTrackAudioStreamUrl(path: string): Promise<string> {
  const base = await getApiBaseUrl();
  return `${base}/api/tracks/audio?path=${encodeURIComponent(path)}`;
}

export async function revealPathInOs(path: string): Promise<void> {
  try {
    await invoke('reveal_path', { path });
    return;
  } catch {
    await apiFetch<{ ok: boolean }>('/api/fs/reveal', {
      method: 'POST',
      body: JSON.stringify({ path }),
    });
  }
}
