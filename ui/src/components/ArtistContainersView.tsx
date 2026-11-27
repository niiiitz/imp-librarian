import React from 'react';
import { ArtistRebuildProposal, revealPathInOs, StagedOperationInput } from '../api';

interface ArtistContainersViewProps {
  proposals: ArtistRebuildProposal[];
  loading: boolean;
  onRefresh: () => void;
  onStage: (items: StagedOperationInput[]) => void;
  onDismiss: (clusterKey: string) => void;
}

export const ArtistContainersView: React.FC<ArtistContainersViewProps> = ({
  proposals,
  loading,
  onRefresh,
  onStage,
  onDismiss,
}) => {
  return (
    <div>
      <div className="card-header">
        <div>
          <h2 style={{ margin: 0, fontSize: 16 }}>Artist Container Rebuilder</h2>
          <p className="muted" style={{ margin: '4px 0 0' }}>
            Detects split artist folders (<code>The Band</code> / <code>Band, The</code>),{' '}
            <code>feat.</code> container leaks, flat <code>Artist - Album</code> dirs, and single-artist releases stranded in{' '}
            <code>Unknown Artist</code> or <code>Various Artists</code>.
          </p>
        </div>
        <button className="btn" onClick={onRefresh} disabled={loading}>
          {loading ? 'Scanning…' : 'Re-scan Artist Folders'}
        </button>
      </div>

      {proposals.length === 0 ? (
        <div className="card muted">
          No split or misplaced artist container folders detected in the current cached inventory.
        </div>
      ) : (
        proposals.map((p) => (
          <div key={p.id} className="card">
            <div className="card-header">
              <div>
                <div className="row-gap">
                  <strong>{p.canonical_artist}</strong>
                  <span className="pill accent">{p.track_count} tracks</span>
                  {p.reasons.map((r) => (
                    <span key={r} className="pill">
                      {r}
                    </span>
                  ))}
                </div>
                <div className="muted" style={{ fontSize: 11, marginTop: 4 }}>
                  Target Container: <code>{p.target_artist_dir}</code>
                </div>
              </div>
              <div className="row-gap">
                {p.source_folders[0] && (
                  <button
                    className="btn"
                    onClick={() => revealPathInOs(p.source_folders[0].folder_path)}
                  >
                    Reveal Source
                  </button>
                )}
                <button className="btn" onClick={() => onDismiss(p.cluster_key)}>
                  Dismiss
                </button>
                <button className="btn primary" onClick={() => onStage(p.all_operations)}>
                  Stage Rebuild ({p.all_operations.length})
                </button>
              </div>
            </div>

            <div className="row-gap" style={{ marginBottom: 6 }}>
              {p.source_folders.map((sf) => (
                <span key={sf.folder_path} className="pill warn">
                  {sf.display_name} ({sf.track_count})
                </span>
              ))}
            </div>

            {p.sample_diffs.slice(0, 4).map((d) => (
              <div key={d.old_path} className="diff-box">
                <div className="diff-old">− {d.old_path}</div>
                <div className="diff-new">+ {d.new_path}</div>
              </div>
            ))}
          </div>
        ))
      )}
    </div>
  );
};
