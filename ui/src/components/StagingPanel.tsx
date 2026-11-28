import React, { useState } from 'react';
import {
  ApplyProgressSnapshot,
  PreflightReport,
  StagedOperationView,
  UndoJournalSummaryRow,
} from '../api';

interface StagingPanelProps {
  staged: StagedOperationView[];
  preflight: PreflightReport | null;
  journals: UndoJournalSummaryRow[];
  applying: boolean;
  applyProgress?: ApplyProgressSnapshot | null;
  onPreflight: () => void;
  onApply: (label: string) => void;
  onRemoveItem: (id: string) => void;
  onClearAll: () => void;
  onUndoJournal: (id: string) => void;
}

export const StagingPanel: React.FC<StagingPanelProps> = ({
  staged,
  preflight,
  journals,
  applying,
  applyProgress,
  onPreflight,
  onApply,
  onRemoveItem,
  onClearAll,
  onUndoJournal,
}) => {
  const [label, setLabel] = useState('');

  return (
    <aside className="staging-pane">
      <div className="card-header" style={{ marginBottom: 0 }}>
        <strong style={{ fontSize: 14 }}>Staging Queue ({staged.length})</strong>
        <div className="row-gap">
          <button className="btn" onClick={onPreflight} disabled={staged.length === 0 || applying}>
            Preflight
          </button>
          <button className="btn" onClick={onClearAll} disabled={staged.length === 0 || applying}>
            Clear
          </button>
        </div>
      </div>

      {preflight && (
        <div className="card" style={{ marginBottom: 0 }}>
          <div className="row-gap">
            <span className="pill ok">Ready: {preflight.ready_count}</span>
            {preflight.blocked_count > 0 && (
              <span className="pill danger">Blocked: {preflight.blocked_count}</span>
            )}
            {preflight.active_playback_conflicts > 0 && (
              <span className="pill warn">
                Playing in Imp: {preflight.active_playback_conflicts}
              </span>
            )}
          </div>
          {preflight.issues.slice(0, 4).map((iss) => (
            <div key={iss.operation_id} className="muted" style={{ fontSize: 11, marginTop: 4 }}>
              • {iss.message}
            </div>
          ))}
        </div>
      )}

      {staged.length > 0 && (
        <div className="row-gap">
          <input
            className="input"
            style={{ flex: 1 }}
            placeholder="Batch label (optional)"
            value={label}
            onChange={(e) => setLabel(e.target.value)}
          />
          <button
            className="btn primary"
            disabled={applying}
            onClick={() => {
              onApply(label);
              setLabel('');
            }}
          >
            {applying
              ? applyProgress?.active
                ? `Applying ${applyProgress.processed_ops}/${applyProgress.total_ops}…`
                : 'Applying…'
              : `Apply (${staged.length})`}
          </button>
        </div>
      )}

      {applying && applyProgress && applyProgress.total_ops > 0 && (
        <div className="diff-box" style={{ borderColor: 'var(--accent)', marginBottom: 4 }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', fontSize: 11, marginBottom: 4 }}>
            <strong>
              {applyProgress.processed_ops} / {applyProgress.total_ops} Applied
            </strong>
            <span>
              <span className="pill ok">{applyProgress.succeeded_ops} OK</span>{' '}
              {applyProgress.failed_ops > 0 && (
                <span className="pill danger">{applyProgress.failed_ops} Failed</span>
              )}
            </span>
          </div>
          <div style={{ height: 6, background: '#1e2433', borderRadius: 4, overflow: 'hidden', marginBottom: 4 }}>
            <div
              style={{
                height: '100%',
                width: `${Math.min(
                  100,
                  Math.round((applyProgress.processed_ops / Math.max(1, applyProgress.total_ops)) * 100),
                )}%`,
                background: 'var(--accent)',
                transition: 'width 0.25s ease',
              }}
            />
          </div>
          <div className="muted" style={{ fontSize: 10 }}>
            {applyProgress.message}
          </div>
        </div>
      )}

      <div>
        {staged.length === 0 ? (
          <div className="muted" style={{ fontSize: 12 }}>
            No operations staged. Stage an Artist Rebuild, Consolidation, or Tag/Art edit to preview exact diffs here.
          </div>
        ) : (
          staged.map((op) => (
            <div key={op.id} className="card" style={{ padding: 10 }}>
              <div className="card-header" style={{ marginBottom: 4 }}>
                <div className="row-gap">
                  <span className="pill accent">{op.kind.replace(/_/g, ' ')}</span>
                  {op.status !== 'staged' && <span className="pill warn">{op.status}</span>}
                </div>
                <button className="btn" style={{ padding: '2px 7px' }} onClick={() => onRemoveItem(op.id)}>
                  ×
                </button>
              </div>
              {!op.new_path && op.old_path && (
                <div className="muted" style={{ fontSize: 11, marginBottom: 4 }} title={op.old_path}>
                  {op.old_path.split('/').pop()}
                </div>
              )}
              {op.new_path && (
                <div className="diff-box">
                  <div className="diff-old">− {op.old_path}</div>
                  <div className="diff-new">+ {op.new_path}</div>
                </div>
              )}
              {op.payload.tag_diffs.map((td) => (
                <div key={td.field} className="diff-box">
                  <span className="muted">{td.field}: </span>
                  <span className="diff-old">{td.old_value || '(empty)'}</span>
                  <span> → </span>
                  <span className="diff-new">{td.new_value}</span>
                </div>
              ))}
              {op.payload.new_art_summary && (
                <div className="diff-box">
                  <span className="muted">Cover Art: </span>
                  <span className="diff-old">{op.payload.old_art_summary || 'None'}</span>
                  <span> → </span>
                  <span className="diff-new">{op.payload.new_art_summary}</span>
                </div>
              )}
              {op.error_message && (
                <div style={{ color: '#fda4af', fontSize: 11, marginTop: 4 }}>{op.error_message}</div>
              )}
            </div>
          ))
        )}
      </div>

      <hr style={{ borderColor: 'var(--border)', width: '100%' }} />

      <div>
        <strong style={{ fontSize: 13 }}>Undo Journals ({journals.length})</strong>
        <div style={{ marginTop: 8 }}>
          {journals.length === 0 ? (
            <div className="muted" style={{ fontSize: 12 }}>No applied batches yet.</div>
          ) : (
            journals.map((j) => (
              <div key={j.journal_id} className="card" style={{ padding: 10 }}>
                <div className="card-header" style={{ marginBottom: 2 }}>
                  <div>
                    <div style={{ fontWeight: 600 }}>{j.label}</div>
                    <div className="muted" style={{ fontSize: 11 }}>
                      {j.entry_count} changes · {new Date(j.created_at * 1000).toLocaleString()}
                    </div>
                  </div>
                  {j.undone_at ? (
                    <span className="pill">Undone</span>
                  ) : (
                    <button className="btn warn" onClick={() => onUndoJournal(j.journal_id)}>
                      Undo
                    </button>
                  )}
                </div>
              </div>
            ))
          )}
        </div>
      </div>
    </aside>
  );
};
