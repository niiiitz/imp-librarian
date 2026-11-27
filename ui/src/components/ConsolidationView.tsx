import React from 'react';
import {
  FormatVariantGroup,
  revealPathInOs,
  SplitReleaseGroup,
  StagedOperationInput,
} from '../api';

interface ConsolidationViewProps {
  formatVariants: FormatVariantGroup[];
  splitReleases: SplitReleaseGroup[];
  loading: boolean;
  onRefresh: () => void;
  onRescanLibrary: () => void;
  onStage: (items: StagedOperationInput[]) => void;
  onDismiss: (clusterKey: string) => void;
}

function formatMb(bytes: number): string {
  if (bytes <= 0) return '0 MB';
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export const ConsolidationView: React.FC<ConsolidationViewProps> = ({
  formatVariants,
  splitReleases,
  loading,
  onRefresh,
  onRescanLibrary,
  onStage,
  onDismiss,
}) => {
  return (
    <div>
      <div className="card-header">
        <div>
          <h2 style={{ margin: 0, fontSize: 16 }}>Consolidation & Format-Variant Guard</h2>
          <p className="muted" style={{ margin: '4px 0 0' }}>
            Separates overlapping quality twins (e.g. Steam OST <code>FLAC</code> + <code>MP3</code>) from safe complementary split merges.
            Audio files are never deleted automatically.
          </p>
        </div>
        <div className="row-gap">
          <button className="btn" onClick={onRefresh} disabled={loading}>
            {loading ? 'Scanning…' : 'Re-scan Consolidation'}
          </button>
          <button className="btn primary" onClick={onRescanLibrary}>
            Let&apos;s See What You Did There (Rescan)
          </button>
        </div>
      </div>

      <h3 style={{ fontSize: 13, margin: '14px 0 8px' }}>
        Parallel Format Variants / Quality Twins ({formatVariants.length})
      </h3>
      {formatVariants.length === 0 ? (
        <div className="card muted">No overlapping quality twins detected.</div>
      ) : (
        formatVariants.map((fv) => (
          <div key={fv.id} className="card">
            <div className="card-header">
              <div>
                <div className="row-gap">
                  <strong>
                    {fv.artist} — {fv.album_title}
                  </strong>
                  <span className="pill warn">
                    Overlap {Math.round(fv.overlap_ratio * 100)}%
                  </span>
                  {fv.is_steam_managed && (
                    <span className="pill accent">Steam OST (Read-Only)</span>
                  )}
                </div>
                <div className="muted" style={{ fontSize: 11.5, marginTop: 4 }}>
                  {fv.recommendation}
                </div>
              </div>
              <div className="row-gap">
                {fv.folders[0] && (
                  <button
                    className="btn"
                    onClick={() => revealPathInOs(fv.folders[0].parent_dir)}
                  >
                    Reveal Parent Folder
                  </button>
                )}
                <button className="btn" onClick={() => onDismiss(fv.cluster_key)}>
                  Keep As-Is
                </button>
                {!fv.is_steam_managed && fv.separate_format_operations.length > 0 && (
                  <button
                    className="btn primary"
                    onClick={() => onStage(fv.separate_format_operations)}
                  >
                    Stage Format-Separated ({fv.separate_format_operations.length})
                  </button>
                )}
              </div>
            </div>

            {fv.folders.map((f) => (
              <div key={f.folder_path} className="diff-box" style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
                <span>
                  <span className="pill" style={{ marginRight: 8 }}>
                    {f.codec_summary} · {f.track_count} tracks · {formatMb(f.total_bytes)}
                  </span>
                  <code>{f.folder_path}</code>
                </span>
                <button className="btn" onClick={() => revealPathInOs(f.folder_path)}>
                  Reveal
                </button>
              </div>
            ))}
          </div>
        ))
      )}

      <h3 style={{ fontSize: 13, margin: '18px 0 8px' }}>
        Complementary Split Releases — Safe to Merge ({splitReleases.length})
      </h3>
      {splitReleases.length === 0 ? (
        <div className="card muted">No split releases needing consolidation.</div>
      ) : (
        splitReleases.map((sr) => (
          <div key={sr.id} className="card">
            <div className="card-header">
              <div>
                <div className="row-gap">
                  <strong>
                    {sr.artist} — {sr.album_title}
                  </strong>
                  <span className="pill ok">{sr.badge}</span>
                  <span className="pill">{sr.track_count} tracks</span>
                </div>
                <div className="muted" style={{ fontSize: 11, marginTop: 4 }}>
                  Target: <code>{sr.target_dir}</code>
                  {sr.ost_target_dir && (
                    <>
                      {' '}
                      or <code>{sr.ost_target_dir}</code>
                    </>
                  )}
                </div>
              </div>
              <div className="row-gap">
                <button className="btn" onClick={() => revealPathInOs(sr.target_dir)}>
                  Reveal Target
                </button>
                <button className="btn" onClick={() => onDismiss(sr.cluster_key)}>
                  Dismiss
                </button>
                {sr.top_level_operations && sr.top_level_operations.length > 0 && (
                  <button
                    className="btn primary"
                    title={`Consolidate into top-level OST container: ${sr.top_level_target_dir}`}
                    onClick={() => onStage(sr.top_level_operations!)}
                  >
                    Stage Top-Level OST Folder ({sr.top_level_operations.length})
                  </button>
                )}
                {sr.ost_operations && sr.ost_operations.length > 0 && (
                  <button
                    className="btn warn"
                    title={`Consolidate into ${sr.ost_target_dir}`}
                    onClick={() => onStage(sr.ost_operations!)}
                  >
                    Stage to /Soundtracks/ ({sr.ost_operations.length})
                  </button>
                )}
                <button
                  className={
                    sr.top_level_operations && sr.top_level_operations.length > 0
                      ? 'btn'
                      : 'btn primary'
                  }
                  onClick={() => onStage(sr.operations)}
                >
                  {sr.ost_operations && sr.ost_operations.length > 0
                    ? `Stage to /Various Artists/ (${sr.operations.length})`
                    : `Stage Merge (${sr.operations.length})`}
                </button>
              </div>
            </div>

            {sr.operations.slice(0, 4).map((op) => (
              <div key={op.old_path} className="diff-box">
                <div className="diff-old">− {op.old_path}</div>
                {op.new_path && <div className="diff-new">+ {op.new_path}</div>}
              </div>
            ))}
          </div>
        ))
      )}
    </div>
  );
};
