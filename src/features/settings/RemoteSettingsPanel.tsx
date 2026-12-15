import { useEffect, useMemo, useRef, useState } from 'react';
import { SectionCard } from '../../components/SectionCard';
import type { RemoteBackendType, RemoteCacheStatus, RemoteTarget, StorageStatus } from '../../types/aria';
import {
  clearRemoteCache,
  clearRemoteTarget,
  deleteRemoteTarget,
  getRemoteCacheStatus,
  getRemoteTargets,
  saveRemoteTarget,
  startGdriveAuthFlow,
  completeGdriveAuthFlow,
  openUrl,
  copyToClipboard,
  syncRemoteTarget,
  syncAllRemoteTargets,
  testRemoteTarget,
  listenToAppEvents,
} from '../../lib/aria';

type RemoteSettingsPanelProps = {
  targets: RemoteTarget[];
  onTargetsChange: (targets: RemoteTarget[]) => void;
  autoSyncOnStartup?: boolean;
  onAutoSyncOnStartupChange?: (enabled: boolean) => void;
  remoteStorageOnly?: boolean;
  onRemoteStorageOnlyChange?: (enabled: boolean) => void;
  collapsible?: boolean;
  targetsCollapsed?: boolean;
  onTargetsCollapsedChange?: (collapsed: boolean) => void;
  cacheCollapsed?: boolean;
  onCacheCollapsedChange?: (collapsed: boolean) => void;
};

export function RemoteSettingsPanel({
  targets,
  onTargetsChange,
  autoSyncOnStartup = false,
  onAutoSyncOnStartupChange,
  remoteStorageOnly = false,
  onRemoteStorageOnlyChange,
  collapsible = false,
  targetsCollapsed,
  onTargetsCollapsedChange,
  cacheCollapsed,
  onCacheCollapsedChange,
}: RemoteSettingsPanelProps) {
  const [isAddDialogOpen, setIsAddDialogOpen] = useState(false);
  const [editingTarget, setEditingTarget] = useState<RemoteTarget | null>(null);
  const [testingTargetId, setTestingTargetId] = useState<string | null>(null);
  const [testResults, setTestResults] = useState<Record<string, StorageStatus>>({});
  const [actionError, setActionError] = useState<string | null>(null);
  const [cacheStatus, setCacheStatus] = useState<RemoteCacheStatus | null>(null);
  const [isClearing, setIsClearing] = useState(false);
  const [syncingTargetIds, setSyncingTargetIds] = useState<Set<string>>(new Set());
  const [isSyncingAll, setIsSyncingAll] = useState(false);
  const [syncStatusMessages, setSyncStatusMessages] = useState<Record<string, string>>({});
  const [syncBanner, setSyncBanner] = useState<string | null>(null);
  const [clearingTargetId, setClearingTargetId] = useState<string | null>(null);
  const [confirmClearTarget, setConfirmClearTarget] = useState<RemoteTarget | null>(null);
  const [confirmDeleteTarget, setConfirmDeleteTarget] = useState<RemoteTarget | null>(null);
  const [confirmClearCache, setConfirmClearCache] = useState(false);

  useEffect(() => {
    let cancelled = false;
    getRemoteCacheStatus()
      .then((status) => {
        if (!cancelled) {
          setCacheStatus(status);
        }
      })
      .catch(console.error);

    let unlisten: (() => void) | undefined;
    listenToAppEvents((event) => {
      if (cancelled) return;
      if (event.topic === 'remote') {
        if (event.payload.kind === 'sync_progress') {
          const payload = event.payload.payload;
          setSyncStatusMessages((prev) => ({
            ...prev,
            [payload.targetId]: `Syncing (${payload.completedAlbums}/${payload.totalAlbums}): ${payload.currentAlbum || payload.status}`,
          }));
        } else if (event.payload.kind === 'sync_completed') {
          const payload = event.payload.payload;
          setSyncingTargetIds((prev) => {
            const next = new Set(prev);
            next.delete(payload.targetId);
            return next;
          });
          setSyncStatusMessages((prev) => {
            const next = { ...prev };
            delete next[payload.targetId];
            return next;
          });
          if (payload.success) {
            setSyncBanner(
              `✓ ${payload.targetName}: synced ${payload.newAlbumsCount} new album(s) (${payload.newTracksCount} track(s))`
            );
          } else {
            setActionError(`Sync failed for ${payload.targetName}: ${payload.errorMessage ?? 'Unknown error'}`);
          }
        }
      }
    })
      .then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(console.error);

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  async function handleSync(target: RemoteTarget) {
    const targetId = target.id;
    const isPullSync = remoteStorageOnly || isReadOnlyRemoteTarget(target);
    setSyncingTargetIds((prev) => new Set(prev).add(targetId));
    setActionError(null);
    setSyncBanner(null);
    try {
      const result = await syncRemoteTarget(targetId);
      if (result.success) {
        setSyncBanner(
          isPullSync
            ? `✓ ${result.targetName}: synced ${result.newAlbumsCount} new album(s) (${result.newTracksCount} track(s)) from remote`
            : `✓ ${result.targetName}: synced to remote, uploaded ${result.newAlbumsCount} album(s) (${result.newTracksCount} track(s))`
        );
      }
    } catch (err) {
      setActionError(`Sync error: ${String(err)}`);
    } finally {
      setSyncingTargetIds((prev) => {
        const next = new Set(prev);
        next.delete(targetId);
        return next;
      });
    }
  }

  async function handleSyncAll() {
    if (targetsCollapsed) {
      onTargetsCollapsedChange?.(false);
    }
    setIsSyncingAll(true);
    setActionError(null);
    setSyncBanner(null);
    try {
      const results = await syncAllRemoteTargets();
      const totalAlbums = results.reduce((acc, r) => acc + r.newAlbumsCount, 0);
      const totalTracks = results.reduce((acc, r) => acc + r.newTracksCount, 0);
      const actionDesc = remoteStorageOnly
        ? `${totalAlbums} new album(s) (${totalTracks} track(s)) imported from remote`
        : `${totalAlbums} album(s) (${totalTracks} track(s)) uploaded to remote`;
      setSyncBanner(`✓ Completed remote sync: ${actionDesc}`);
    } catch (err) {
      setActionError(`Sync All error: ${String(err)}`);
    } finally {
      setIsSyncingAll(false);
    }
  }

  async function handleConfirmClearCache() {
    setConfirmClearCache(false);
    setIsClearing(true);
    setActionError(null);
    try {
      await clearRemoteCache();
      const updated = await getRemoteCacheStatus();
      setCacheStatus(updated);
    } catch (err) {
      setActionError(`Failed to clear cache: ${String(err)}`);
    } finally {
      setIsClearing(false);
    }
  }

  async function handleTest(targetId: string) {
    setTestingTargetId(targetId);
    setActionError(null);
    try {
      const status = await testRemoteTarget(targetId);
      setTestResults((prev) => ({ ...prev, [targetId]: status }));
    } catch (err) {
      setActionError(`Test failed: ${String(err)}`);
    } finally {
      setTestingTargetId(null);
    }
  }

  async function handleConfirmDeleteTarget() {
    if (!confirmDeleteTarget) return;
    const target = confirmDeleteTarget;
    setConfirmDeleteTarget(null);
    setActionError(null);
    try {
      const updated = await deleteRemoteTarget(target.id);
      onTargetsChange(updated);
    } catch (err) {
      setActionError(`Failed to delete target: ${String(err)}`);
    }
  }

  async function handleToggle(target: RemoteTarget) {
    try {
      const updated = await saveRemoteTarget({
        ...target,
        isEnabled: !target.isEnabled,
      });
      onTargetsChange(updated);
    } catch (err) {
      setActionError(`Failed to update target: ${String(err)}`);
    }
  }

  async function handleConfirmClearRemote() {
    if (!confirmClearTarget) return;
    const target = confirmClearTarget;
    setConfirmClearTarget(null);
    setClearingTargetId(target.id);
    setActionError(null);
    try {
      const status = await clearRemoteTarget(target.id);
      setTestResults((prev) => ({ ...prev, [target.id]: status }));
      setSyncBanner(
        `Cleared all remote data from "${target.name}". Remote storage is now empty and sync tracking has been reset — you can start over fresh.`
      );
    } catch (err) {
      setActionError(`Failed to clear remote storage for "${target.name}": ${String(err)}`);
    } finally {
      setClearingTargetId(null);
    }
  }

  return (
    <div className="pane-stack settings-pane__group">
      <SectionCard
        collapsed={targetsCollapsed}
        collapsible={collapsible}
        eyebrow="Cloud & Remote"
        onCollapsedChange={onTargetsCollapsedChange}
        title="Remote storage targets"
        actions={
          <div style={{ display: 'flex', gap: '0.4rem' }}>
            {targets.some((t) => t.isEnabled) ? (
              <button
                className="ghost-button"
                disabled={isSyncingAll || syncingTargetIds.size > 0}
                onClick={() => void handleSyncAll()}
                type="button"
              >
                {isSyncingAll
                  ? 'Syncing all...'
                  : remoteStorageOnly
                  ? 'Sync all from remote'
                  : 'Sync all to remote'}
              </button>
            ) : null}
            <button
              className="ghost-button"
              onClick={() => setIsAddDialogOpen(true)}
              type="button"
            >
              Add remote
            </button>
          </div>
        }
      >
        <p className="panel-copy">
          Configure remote storage targets (Google Drive, SMB network share, WebDAV, or local/mounted filesystem)
          to upload albums with pre-extracted classical manifests and library master indexes.
        </p>

        {syncBanner ? (
          <div
            style={{
              padding: '0.6rem 0.8rem',
              borderRadius: '6px',
              background: 'rgba(76, 175, 80, 0.15)',
              color: '#81c784',
              fontSize: '0.85rem',
              marginBottom: '1rem',
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
            }}
          >
            <span>{syncBanner}</span>
            <button
              className="ghost-button"
              onClick={() => setSyncBanner(null)}
              style={{ fontSize: '0.75rem', padding: '2px 6px', height: 'auto' }}
              type="button"
            >
              ✕
            </button>
          </div>
        ) : null}

        {actionError ? (
          <div className="error-banner" style={{ marginBottom: '1rem' }}>
            {actionError}
          </div>
        ) : null}

        <div className="metrics-grid">
          <div>
            <span>Configured Remotes</span>
            <strong>{targets.length}</strong>
          </div>
          <div>
            <span>Enabled Remotes</span>
            <strong>{targets.filter((t) => t.isEnabled).length}</strong>
          </div>
        </div>

        <div style={{ display: 'grid', gap: '0.8rem', marginTop: '1rem' }}>
          {targets.length === 0 ? (
            <p className="panel-copy" style={{ fontStyle: 'italic' }}>
              No remote storage targets configured yet. Click &ldquo;Add remote&rdquo; to connect Google Drive, SMB share, WebDAV, or filesystem path.
            </p>
          ) : (
            targets.map((target) => {
              const status = testResults[target.id];
              const isTesting = testingTargetId === target.id;

              return (
                <div
                  key={target.id}
                  style={{
                    padding: '0.8rem 1rem',
                    borderRadius: '8px',
                    border: '1px solid var(--border-subtle)',
                    background: 'var(--surface-sunken)',
                  }}
                >
                  <div
                    style={{
                      display: 'flex',
                      alignItems: 'center',
                      justifyContent: 'space-between',
                      marginBottom: '0.4rem',
                    }}
                  >
                    <div>
                      <strong style={{ fontSize: '0.95rem' }}>{target.name}</strong>
                      <span
                        style={{
                          marginLeft: '0.6rem',
                          fontSize: '0.75rem',
                          padding: '2px 8px',
                          borderRadius: '12px',
                          background: 'var(--surface-elevated)',
                          color: 'var(--muted)',
                        }}
                      >
                        {formatBackendLabel(target.backendType)}
                      </span>
                    </div>

                    <div style={{ display: 'flex', gap: '0.4rem' }}>
                      <button
                        className="ghost-button"
                        disabled={syncingTargetIds.has(target.id) || !target.isEnabled}
                        onClick={() => void handleSync(target)}
                        style={{ fontSize: '0.8rem', padding: '2px 8px' }}
                        title={
                          remoteStorageOnly || isReadOnlyRemoteTarget(target)
                            ? 'Sync library metadata and tracks from this remote target'
                            : 'Upload local library albums to this remote target'
                        }
                        type="button"
                      >
                        {syncingTargetIds.has(target.id)
                          ? 'Syncing...'
                          : remoteStorageOnly || isReadOnlyRemoteTarget(target)
                          ? 'Sync from remote'
                          : 'Sync'}
                      </button>
                      <button
                        className="ghost-button"
                        onClick={() => setEditingTarget(target)}
                        style={{ fontSize: '0.8rem', padding: '2px 8px' }}
                        type="button"
                      >
                        Edit
                      </button>
                      <button
                        className="ghost-button"
                        disabled={isTesting}
                        onClick={() => handleTest(target.id)}
                        style={{ fontSize: '0.8rem', padding: '2px 8px' }}
                        type="button"
                      >
                        {isTesting ? 'Testing...' : 'Test'}
                      </button>
                      <button
                        className="ghost-button"
                        onClick={() => handleToggle(target)}
                        style={{ fontSize: '0.8rem', padding: '2px 8px' }}
                        type="button"
                      >
                        {target.isEnabled ? 'Disable' : 'Enable'}
                      </button>
                      {!isReadOnlyRemoteTarget(target) ? (
                        <button
                          className="ghost-button"
                          disabled={clearingTargetId === target.id || syncingTargetIds.has(target.id)}
                          onClick={() => setConfirmClearTarget(target)}
                          style={{ fontSize: '0.8rem', padding: '2px 8px', color: '#ffb74d' }}
                          type="button"
                        >
                          {clearingTargetId === target.id ? 'Clearing...' : 'Clear remote'}
                        </button>
                      ) : null}
                      <button
                        className="ghost-button"
                        onClick={() => setConfirmDeleteTarget(target)}
                        style={{ fontSize: '0.8rem', padding: '2px 8px', color: '#e57373' }}
                        type="button"
                      >
                        Delete
                      </button>
                    </div>
                  </div>

                  {syncStatusMessages[target.id] ? (
                    <div
                      style={{
                        marginBottom: '0.4rem',
                        fontSize: '0.8rem',
                        padding: '0.3rem 0.5rem',
                        borderRadius: '4px',
                        background: 'rgba(96, 165, 250, 0.1)',
                        color: '#60a5fa',
                      }}
                    >
                      {syncStatusMessages[target.id]}
                    </div>
                  ) : null}

                  <div style={{ fontSize: '0.8rem', color: 'var(--muted)' }}>
                    Quota: {target.storageLimitBytes ? formatBytes(target.storageLimitBytes) : 'Unlimited'}
                    {' • '}
                    Status: {target.isEnabled ? 'Active' : 'Disabled'}
                  </div>

                  {getTargetConfigSummary(target) ? (
                    <div style={{ fontSize: '0.8rem', color: 'var(--muted)', marginTop: '0.2rem' }}>
                      {getTargetConfigSummary(target)}
                    </div>
                  ) : null}

                  {status ? (
                    <div
                      style={{
                        marginTop: '0.5rem',
                        fontSize: '0.8rem',
                        padding: '0.4rem 0.6rem',
                        borderRadius: '4px',
                        background: status.isConnected ? 'rgba(76, 175, 80, 0.1)' : 'rgba(244, 67, 54, 0.1)',
                        color: status.isConnected ? '#81c784' : '#e57373',
                      }}
                    >
                      {status.isConnected ? '✓ Connected' : '✗ Connection Failed'}: {status.message}
                      {status.storageUsage ? (
                        <div style={{ marginTop: '0.2rem', color: 'var(--muted)' }}>
                          Used: {formatBytes(status.storageUsage.usedBytes)}
                          {status.storageUsage.totalBytes ? ` / ${formatBytes(status.storageUsage.totalBytes)}` : ''}
                          {status.storageUsage.freeBytes ? ` (${formatBytes(status.storageUsage.freeBytes)} free)` : ''}
                        </div>
                      ) : null}
                    </div>
                  ) : null}
                </div>
              );
            })
          )}
        </div>

        <div style={{ marginTop: '1.25rem', paddingTop: '1rem', borderTop: '1px solid rgba(255, 255, 255, 0.08)' }}>
          <label style={{ display: 'flex', alignItems: 'center', gap: '0.6rem', cursor: 'pointer', fontWeight: 500 }}>
            <input
              type="checkbox"
              checked={autoSyncOnStartup}
              onChange={(e) => onAutoSyncOnStartupChange?.(e.target.checked)}
            />
            <span>Automatically sync remote storage on startup</span>
          </label>
          <p className="dialog-section__note" style={{ marginTop: '0.35rem', marginLeft: '1.6rem' }}>
            When disabled (recommended), Aria loads your library instantly from the local database on startup and only syncs when you click &quot;Refresh from Remote&quot;. Newly added targets will still perform their first initial sync.
          </p>

          <label style={{ display: 'flex', alignItems: 'center', gap: '0.6rem', cursor: 'pointer', fontWeight: 500, marginTop: '1rem' }}>
            <input
              type="checkbox"
              checked={remoteStorageOnly}
              onChange={(e) => onRemoteStorageOnlyChange?.(e.target.checked)}
            />
            <span>Remote storage only</span>
          </label>
          <p className="dialog-section__note" style={{ marginTop: '0.35rem', marginLeft: '1.6rem' }}>
            If unchecked, writable remotes sync from local to remote and only local tracks plus read-only Drive targets appear in the library. If checked, all remotes pull into the library and only remote tracks are shown.
          </p>
        </div>
      </SectionCard>

      <SectionCard
        collapsed={cacheCollapsed}
        collapsible={collapsible}
        eyebrow="Streaming & Cache"
        onCollapsedChange={onCacheCollapsedChange}
        title="Client-side audio cache"
        actions={
          <button
            className="ghost-button"
            disabled={isClearing || !cacheStatus || cacheStatus.totalCachedTracks === 0}
            onClick={() => setConfirmClearCache(true)}
            type="button"
          >
            {isClearing ? 'Clearing...' : 'Clear cache'}
          </button>
        }
      >
        <p className="panel-copy">
          Aria downloads remote tracks atomically to local disk before playback to ensure bit-perfect,
          uninterrupted playback. A 3-track sliding window prefetches upcoming tracks in the background
          and automatically evicts older played tracks in LRU order.
        </p>

        <div className="metrics-grid">
          <div>
            <span>Cached Tracks</span>
            <strong>{cacheStatus ? cacheStatus.totalCachedTracks : '—'}</strong>
          </div>
          <div>
            <span>Disk Space Used</span>
            <strong>{cacheStatus ? formatBytes(cacheStatus.totalCachedBytes) : '—'}</strong>
          </div>
          <div>
            <span>Sliding Window</span>
            <strong>{cacheStatus ? `${cacheStatus.windowSize} tracks` : '3 tracks'}</strong>
          </div>
        </div>

        {cacheStatus?.cacheDir ? (
          <div style={{ marginTop: '0.8rem', fontSize: '0.75rem', color: 'var(--muted)' }}>
            <span>Cache directory: </span>
            <code style={{ background: 'var(--surface-sunken)', padding: '2px 6px', borderRadius: '4px' }}>
              {cacheStatus.cacheDir}
            </code>
          </div>
        ) : null}
      </SectionCard>

      {isAddDialogOpen ? (
        <AddRemoteDialog
          onClose={() => setIsAddDialogOpen(false)}
          onAdded={(newTargets) => {
            onTargetsChange(newTargets);
            setIsAddDialogOpen(false);
          }}
        />
      ) : null}

      {editingTarget ? (
        <EditRemoteDialog
          target={editingTarget}
          onClose={() => setEditingTarget(null)}
          onSaved={(newTargets) => {
            onTargetsChange(newTargets);
            setEditingTarget(null);
          }}
        />
      ) : null}

      {confirmClearTarget ? (
        <div
          style={{
            position: 'fixed',
            top: 0,
            left: 0,
            right: 0,
            bottom: 0,
            background: 'rgba(0, 0, 0, 0.75)',
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
            zIndex: 1000,
            backdropFilter: 'blur(4px)',
          }}
        >
          <div
            style={{
              background: 'var(--surface-elevated, #1e1e24)',
              border: '1px solid var(--border-subtle, #333)',
              borderRadius: '12px',
              padding: '1.5rem',
              maxWidth: '460px',
              width: '90%',
              boxShadow: '0 8px 32px rgba(0, 0, 0, 0.5)',
            }}
          >
            <h3 style={{ margin: '0 0 0.8rem 0', fontSize: '1.1rem', color: '#ffb74d' }}>
              Clear Remote Storage
            </h3>
            <p style={{ margin: '0 0 0.8rem 0', fontSize: '0.9rem', lineHeight: '1.4', color: 'var(--foreground)' }}>
              Are you sure you want to clear all synced data from <strong>{confirmClearTarget.name}</strong> ({formatBackendLabel(confirmClearTarget.backendType)})?
            </p>
            <div
              style={{
                background: 'rgba(255, 183, 77, 0.1)',
                borderLeft: '3px solid #ffb74d',
                padding: '0.6rem 0.8rem',
                borderRadius: '4px',
                fontSize: '0.85rem',
                lineHeight: '1.4',
                marginBottom: '1.25rem',
                color: '#ffe082',
              }}
            >
              This will permanently delete all uploaded files, albums, playlists, manifests, and index files stored in this remote storage and reset sync tracking in Aria so you can start over fresh.
              <br /><br />
              <em>Your local music library files will not be affected.</em>
            </div>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: '0.6rem' }}>
              <button
                className="ghost-button"
                onClick={() => setConfirmClearTarget(null)}
                type="button"
              >
                Cancel
              </button>
              <button
                className="ghost-button"
                onClick={() => void handleConfirmClearRemote()}
                style={{
                  background: 'rgba(239, 83, 80, 0.2)',
                  color: '#ef5350',
                  borderColor: '#ef5350',
                }}
                type="button"
              >
                Clear remote storage
              </button>
            </div>
          </div>
        </div>
      ) : null}

      {confirmDeleteTarget ? (
        <div
          className="dialog-backdrop"
          onClick={() => setConfirmDeleteTarget(null)}
          role="presentation"
        >
          <div
            aria-labelledby="delete-remote-dialog-title"
            aria-modal="true"
            className="dialog-card"
            onClick={(event) => event.stopPropagation()}
            role="dialog"
            style={{ maxWidth: '440px' }}
          >
            <div className="dialog-card__header">
              <div>
                <p className="section-card__eyebrow">Remote</p>
                <h3 id="delete-remote-dialog-title">Remove Remote Target</h3>
              </div>
              <button
                className="ghost-button"
                onClick={() => setConfirmDeleteTarget(null)}
                type="button"
              >
                Close
              </button>
            </div>
            <p className="panel-copy">
              Are you sure you want to remove <strong>{confirmDeleteTarget.name}</strong> ({formatBackendLabel(confirmDeleteTarget.backendType)}) from Aria?
            </p>
            <p className="dialog-section__note">
              This removes the saved connection and its indexed remote tracks from Aria. Your files in cloud storage will not be deleted.
            </p>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: '0.6rem', marginTop: '1.2rem' }}>
              <button
                className="ghost-button"
                onClick={() => setConfirmDeleteTarget(null)}
                type="button"
              >
                Cancel
              </button>
              <button
                className="ghost-button"
                onClick={() => void handleConfirmDeleteTarget()}
                style={{
                  background: 'rgba(239, 83, 80, 0.2)',
                  color: '#ef5350',
                  borderColor: '#ef5350',
                }}
                type="button"
              >
                Remove target
              </button>
            </div>
          </div>
        </div>
      ) : null}

      {confirmClearCache ? (
        <div
          className="dialog-backdrop"
          onClick={() => setConfirmClearCache(false)}
          role="presentation"
        >
          <div
            aria-labelledby="clear-cache-dialog-title"
            aria-modal="true"
            className="dialog-card"
            onClick={(event) => event.stopPropagation()}
            role="dialog"
            style={{ maxWidth: '420px' }}
          >
            <div className="dialog-card__header">
              <div>
                <p className="section-card__eyebrow">Cache</p>
                <h3 id="clear-cache-dialog-title">Clear Audio Cache</h3>
              </div>
              <button
                className="ghost-button"
                onClick={() => setConfirmClearCache(false)}
                type="button"
              >
                Close
              </button>
            </div>
            <p className="panel-copy">
              Are you sure you want to clear all cached remote audio files from disk?
            </p>
            <div style={{ display: 'flex', justifyContent: 'flex-end', gap: '0.6rem', marginTop: '1.2rem' }}>
              <button
                className="ghost-button"
                onClick={() => setConfirmClearCache(false)}
                type="button"
              >
                Cancel
              </button>
              <button
                className="ghost-button"
                onClick={() => void handleConfirmClearCache()}
                style={{
                  background: 'rgba(239, 83, 80, 0.2)',
                  color: '#ef5350',
                  borderColor: '#ef5350',
                }}
                type="button"
              >
                Clear cache
              </button>
            </div>
          </div>
        </div>
      ) : null}
    </div>
  );
}

function isReadOnlyRemoteTarget(target: RemoteTarget): boolean {
  if (target.backendType !== 'google_drive') return false;
  try {
    const cfg = JSON.parse(target.configJson || '{}');
    return cfg.scope === 'driveReadonly';
  } catch {
    return false;
  }
}

function formatBackendLabel(backend: RemoteBackendType): string {
  switch (backend) {
    case 'google_drive':
      return 'Google Drive';
    case 'smb':
      return 'SMB (Windows Share)';
    case 'web_dav':
      return 'WebDAV';
    case 'filesystem':
      return 'Local / Mounted Path';
    default:
      return backend;
  }
}

function getTargetConfigSummary(target: RemoteTarget): string {
  try {
    const cfg = JSON.parse(target.configJson || '{}');
    if (target.backendType === 'filesystem') {
      const p = cfg.path || cfg.rootPath || cfg.root_path;
      return p ? `Path: ${p}` : '';
    }
    if (target.backendType === 'google_drive') {
      const f = cfg.rootFolderName || 'Aria';
      const scopeSuffix = cfg.scope === 'driveReadonly' ? ' (Read-only)' : '';
      if (cfg.rootFolderId) {
        return `Drive Folder ID: ${cfg.rootFolderId}${scopeSuffix}`;
      }
      return `Drive Folder: /${f}${scopeSuffix}`;
    }
    if (target.backendType === 'web_dav') {
      return cfg.url ? `URL: ${cfg.url}` : '';
    }
    if (target.backendType === 'smb') {
      const s = cfg.sharePath || (cfg.server && cfg.share ? `\\\\${cfg.server}\\${cfg.share}` : '');
      return s ? `Share: ${s}` : '';
    }
  } catch {
    // ignore
  }
  return '';
}

function parseStorageLimitGb(
  rawValue: string,
): { ok: true; bytes: number | null } | { ok: false; error: string } {
  const trimmed = rawValue.trim();
  if (!trimmed) {
    return { ok: true, bytes: null };
  }
  const parsed = Number(trimmed);
  if (!Number.isFinite(parsed) || parsed <= 0) {
    return { ok: false, error: 'Storage limit must be a positive number of GB.' };
  }
  const bytes = Math.round(parsed * 1024 * 1024 * 1024);
  if (!Number.isSafeInteger(bytes) || bytes <= 0) {
    return { ok: false, error: 'Storage limit is out of valid range.' };
  }
  return { ok: true, bytes };
}

function formatBytes(bytes: number): string {
  if (bytes === 0) return '0 B';
  const k = 1024;
  const sizes = ['B', 'KB', 'MB', 'GB', 'TB'];
  const i = Math.floor(Math.log(bytes) / Math.log(k));
  return `${parseFloat((bytes / Math.pow(k, i)).toFixed(2))} ${sizes[i]}`;
}

const DEFAULT_GOOGLE_CLIENT_ID =
  (import.meta.env.VITE_GOOGLE_CLIENT_ID as string | undefined) ||
  '349985468666-tpsqh0ncm5h114o22js1aoor6kog9536.apps.googleusercontent.com';

type AddRemoteDialogProps = {
  onClose: () => void;
  onAdded: (targets: RemoteTarget[]) => void;
};

function AddRemoteDialog({ onClose, onAdded }: AddRemoteDialogProps) {
  const [backendType, setBackendType] = useState<RemoteBackendType>('filesystem');
  const [name, setName] = useState('');
  const [storageLimitGb, setStorageLimitGb] = useState('');
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Filesystem config
  const [fsRootPath, setFsRootPath] = useState('');

  // WebDAV config
  const [webdavUrl, setWebdavUrl] = useState('');
  const [webdavUsername, setWebdavUsername] = useState('');
  const [webdavPassword, setWebdavPassword] = useState('');

  // SMB config
  const [smbSharePath, setSmbSharePath] = useState('');
  const [smbUsername, setSmbUsername] = useState('');
  const [smbPassword, setSmbPassword] = useState('');
  const [smbDomain, setSmbDomain] = useState('');

  // Google Drive config
  const [gdriveClientId, setGdriveClientId] = useState('');
  const [gdriveClientSecret, setGdriveClientSecret] = useState('');
  const [gdriveFolderName, setGdriveFolderName] = useState('Aria');
  const [gdriveFolderId, setGdriveFolderId] = useState('');
  const [gdriveReadOnlyExisting, setGdriveReadOnlyExisting] = useState(false);
  const [gdriveAuthUrl, setGdriveAuthUrl] = useState<string | null>(null);
  const [showAdvancedGdrive, setShowAdvancedGdrive] = useState(false);
  const [copiedAuthUrl, setCopiedAuthUrl] = useState(false);
  const [authStatusMessage, setAuthStatusMessage] = useState<string | null>(null);
  const isCompletingAuthRef = useRef(false);

  const handleCompleteGdriveAuthRef = useRef(handleCompleteGdriveAuth);
  handleCompleteGdriveAuthRef.current = handleCompleteGdriveAuth;

  useEffect(() => {
    if (!gdriveAuthUrl) return;

    let cancelled = false;
    let unlisten: (() => void) | undefined;
    listenToAppEvents((event) => {
      if (cancelled) return;
      if (event.topic === 'remote' && event.payload.kind === 'google_auth_completed') {
        const payload = event.payload.payload;
        if (payload.success) {
          setAuthStatusMessage('✓ Google authorization successful! Saving target...');
          void handleCompleteGdriveAuthRef.current();
        } else {
          setError(payload.errorMessage ?? 'Google authorization failed');
        }
      }
    })
      .then((fn) => {
        if (cancelled) {
          fn();
        } else {
          unlisten = fn;
        }
      })
      .catch(console.error);

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [gdriveAuthUrl]);

  useEffect(() => {
    if (!gdriveAuthUrl) return;

    function handleWindowFocus() {
      // User returned from browser window; attempt to complete auth automatically
      void handleCompleteGdriveAuth();
    }
    window.addEventListener('focus', handleWindowFocus);
    return () => {
      window.removeEventListener('focus', handleWindowFocus);
    };
  }, [gdriveAuthUrl, name, gdriveFolderName, gdriveFolderId, gdriveReadOnlyExisting, storageLimitGb]);

  async function handleStartGdriveAuth() {
    if (!name.trim()) {
      setError('Please provide a name for this remote target');
      return;
    }
    const effectiveClientId = gdriveClientId.trim().replace(/\/+$/, '') || DEFAULT_GOOGLE_CLIENT_ID;
    const parsedLimit = parseStorageLimitGb(storageLimitGb);
    if (!parsedLimit.ok) {
      setError(parsedLimit.error);
      return;
    }
    const limitBytes = parsedLimit.bytes ?? undefined;
    const folder = gdriveFolderName.trim() || 'Aria';
    const folderId = gdriveFolderId.trim() || undefined;
    const scope = gdriveReadOnlyExisting ? 'driveReadonly' : 'driveFile';
    setError(null);
    setAuthStatusMessage(null);
    setSubmitting(true);
    try {
      const authUrl = await startGdriveAuthFlow(
        effectiveClientId,
        gdriveClientSecret.trim() || undefined,
        name.trim(),
        folder,
        limitBytes,
        folderId,
        scope,
      );
      setGdriveAuthUrl(authUrl);
      try {
        await openUrl(authUrl);
      } catch (openErr) {
        console.warn('Failed to launch browser via openUrl:', openErr);
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setSubmitting(false);
    }
  }

  async function handleCompleteGdriveAuth() {
    if (isCompletingAuthRef.current) {
      return;
    }
    if (!name.trim()) {
      setError('Please provide a name for this remote target');
      return;
    }
    const parsedLimit = parseStorageLimitGb(storageLimitGb);
    if (!parsedLimit.ok) {
      setError(parsedLimit.error);
      return;
    }
    isCompletingAuthRef.current = true;
    setError(null);
    setSubmitting(true);
    try {
      const limitBytes = parsedLimit.bytes ?? undefined;
      const folder = gdriveFolderName.trim() || 'Aria';
      const folderId = gdriveFolderId.trim() || undefined;
      const scope = gdriveReadOnlyExisting ? 'driveReadonly' : 'driveFile';
      const target = await completeGdriveAuthFlow(name.trim(), folder, limitBytes, folderId, scope);
      const updated = await saveRemoteTarget(target);
      onAdded(updated);
    } catch (err) {
      const msg = String(err);
      try {
        const targets = await getRemoteTargets();
        if (targets.some((t: RemoteTarget) => t.backendType === 'google_drive' && (t.name === name.trim() || !name.trim()))) {
          onAdded(targets);
          return;
        }
      } catch {
        // fallback
      }
      setError(msg);
    } finally {
      setSubmitting(false);
      isCompletingAuthRef.current = false;
    }
  }

  async function handleSaveManual() {
    if (!name.trim()) {
      setError('Please enter a target name.');
      return;
    }

    let configJson = '{}';
    if (backendType === 'filesystem') {
      if (!fsRootPath.trim()) {
        setError('Please enter a root path.');
        return;
      }
      configJson = JSON.stringify({
        path: fsRootPath.trim(),
      });
    } else if (backendType === 'web_dav') {
      if (!webdavUrl.trim()) {
        setError('Please enter the WebDAV server URL.');
        return;
      }
      configJson = JSON.stringify({
        url: webdavUrl.trim(),
        username: webdavUsername.trim() || undefined,
        password: webdavPassword.trim() || undefined,
      });
    } else if (backendType === 'smb') {
      if (!smbSharePath.trim()) {
        setError('Please enter the SMB share path (e.g. \\\\server\\share).');
        return;
      }
      const raw = smbSharePath.trim();
      const clean = raw.replace(/^smb:\/\//i, '').replace(/^[/\\]+/, '');
      const slashIndex = clean.search(/[/\\]/);
      const server = slashIndex !== -1 ? clean.slice(0, slashIndex) : clean;
      const share = slashIndex !== -1 ? clean.slice(slashIndex + 1).replace(/[/\\]+$/, '') : '';

      configJson = JSON.stringify({
        server,
        share,
        sharePath: raw,
        username: smbUsername.trim() || undefined,
        password: smbPassword.trim() || undefined,
        domain: smbDomain.trim() || undefined,
      });
    }

    const parsedLimit = parseStorageLimitGb(storageLimitGb);
    if (!parsedLimit.ok) {
      setError(parsedLimit.error);
      return;
    }
    const limitBytes = parsedLimit.bytes;

    const newTarget: RemoteTarget = {
      id: `target-${Date.now()}`,
      name: name.trim(),
      backendType,
      storageLimitBytes: limitBytes,
      isEnabled: true,
      configJson,
    };

    setSubmitting(true);
    setError(null);
    try {
      const updated = await saveRemoteTarget(newTarget);
      onAdded(updated);
    } catch (err) {
      setError(String(err));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <div className="dialog-backdrop" onClick={onClose} role="presentation">
      <div
        aria-labelledby="add-remote-dialog-title"
        aria-modal="true"
        className="dialog-card"
        onClick={(event) => event.stopPropagation()}
        role="dialog"
      >
        <div className="dialog-card__header">
          <div>
            <p className="section-card__eyebrow">Remote</p>
            <h3 id="add-remote-dialog-title">Add Remote Target</h3>
          </div>
          <button className="ghost-button" onClick={onClose} type="button">
            Close
          </button>
        </div>

        {error ? (
          <div className="error-banner" style={{ marginBottom: '1rem' }}>
            {error}
          </div>
        ) : null}

        <div className="field-stack">
          <label className="field-label" htmlFor="backend-type-select">
            Storage Provider
          </label>
          <select
            id="backend-type-select"
            value={backendType}
            onChange={(e) => {
              const nextType = e.target.value as RemoteBackendType;
              setBackendType(nextType);
              if (nextType === 'google_drive' && !name.trim()) {
                setName('Google Drive');
              }
            }}
          >
            <option value="filesystem">Local / Mounted Path (Filesystem)</option>
            <option value="smb">SMB Network Share (Direct Windows Auth)</option>
            <option value="web_dav">WebDAV Server (Nextcloud, Synology, etc.)</option>
            <option value="google_drive">Google Drive (OAuth PKCE)</option>
          </select>
        </div>

        <div className="field-stack">
          <label className="field-label" htmlFor="target-name-input">
            Target Name
          </label>
          <input
            id="target-name-input"
            type="text"
            placeholder="e.g. Synology NAS, Google Drive Mobile"
            value={name}
            onChange={(e) => setName(e.target.value)}
          />
        </div>

        <div className="field-stack">
          <label className="field-label" htmlFor="storage-limit-input">
            Optional Storage Limit (GB)
          </label>
          <input
            id="storage-limit-input"
            type="number"
            placeholder="e.g. 50 (leave empty for unlimited)"
            value={storageLimitGb}
            onChange={(e) => setStorageLimitGb(e.target.value)}
          />
        </div>

        {backendType === 'filesystem' ? (
          <div className="field-stack">
            <label className="field-label" htmlFor="fs-root-input">
              Root Directory Path
            </label>
            <input
              id="fs-root-input"
              type="text"
              placeholder="e.g. D:\CloudSync\Aria or \\server\mount"
              value={fsRootPath}
              onChange={(e) => setFsRootPath(e.target.value)}
            />
          </div>
        ) : null}

        {backendType === 'web_dav' ? (
          <>
            <div className="field-stack">
              <label className="field-label" htmlFor="webdav-url-input">
                WebDAV URL
              </label>
              <input
                id="webdav-url-input"
                type="text"
                placeholder="e.g. https://nas.local:5006/music"
                value={webdavUrl}
                onChange={(e) => setWebdavUrl(e.target.value)}
              />
            </div>
            <div className="field-stack">
              <label className="field-label" htmlFor="webdav-user-input">
                Username
              </label>
              <input
                id="webdav-user-input"
                type="text"
                value={webdavUsername}
                onChange={(e) => setWebdavUsername(e.target.value)}
              />
            </div>
            <div className="field-stack">
              <label className="field-label" htmlFor="webdav-pass-input">
                Password
              </label>
              <input
                id="webdav-pass-input"
                type="password"
                value={webdavPassword}
                onChange={(e) => setWebdavPassword(e.target.value)}
              />
            </div>
          </>
        ) : null}

        {backendType === 'smb' ? (
          <>
            <div className="field-stack">
              <label className="field-label" htmlFor="smb-share-input">
                SMB Share Path (UNC)
              </label>
              <input
                id="smb-share-input"
                type="text"
                placeholder="e.g. \\192.168.1.100\Music"
                value={smbSharePath}
                onChange={(e) => setSmbSharePath(e.target.value)}
              />
            </div>
            <div className="field-stack">
              <label className="field-label" htmlFor="smb-user-input">
                Username (Optional if already logged in)
              </label>
              <input
                id="smb-user-input"
                type="text"
                placeholder="username"
                value={smbUsername}
                onChange={(e) => setSmbUsername(e.target.value)}
              />
            </div>
            <div className="field-stack">
              <label className="field-label" htmlFor="smb-pass-input">
                Password
              </label>
              <input
                id="smb-pass-input"
                type="password"
                value={smbPassword}
                onChange={(e) => setSmbPassword(e.target.value)}
              />
            </div>
            <div className="field-stack">
              <label className="field-label" htmlFor="smb-domain-input">
                Domain / Workgroup (Optional)
              </label>
              <input
                id="smb-domain-input"
                type="text"
                placeholder="WORKGROUP"
                value={smbDomain}
                onChange={(e) => setSmbDomain(e.target.value)}
              />
            </div>
          </>
        ) : null}

        {backendType === 'google_drive' ? (
          <>
            <div className="field-stack">
              <label className="field-label" htmlFor="gdrive-folder-name">
                Drive Folder or Shortcut Name
              </label>
              <input
                id="gdrive-folder-name"
                type="text"
                placeholder="Aria"
                value={gdriveFolderName}
                onChange={(e) => setGdriveFolderName(e.target.value)}
              />
              <div style={{ fontSize: '0.75rem', color: 'var(--muted)', marginTop: '0.2rem' }}>
                Folder or shortcut name in Google Drive (default: "Aria"). Shortcuts pointing to synced folders are followed automatically.
              </div>
            </div>

            <div className="field-stack">
              <label className="field-label" htmlFor="gdrive-folder-id">
                Drive Folder ID or URL (Optional)
              </label>
              <input
                id="gdrive-folder-id"
                type="text"
                placeholder="Optional — paste a Google Drive folder URL or ID"
                value={gdriveFolderId}
                onChange={(e) => setGdriveFolderId(e.target.value)}
              />
              <div style={{ fontSize: '0.75rem', color: 'var(--muted)', marginTop: '0.2rem' }}>
                Overrides folder name lookup — useful for pointing directly at a folder under Computers → My Computer.
              </div>
            </div>

            <label
              className="root-item__toggle"
              style={{ margin: '0.5rem 0 0.25rem 0', fontSize: '0.86rem', color: 'var(--text)' }}
            >
              <input
                checked={gdriveReadOnlyExisting}
                onChange={(e) => setGdriveReadOnlyExisting(e.target.checked)}
                type="checkbox"
              />
              <span>Read existing Drive folders (Read-only, <code>drive.readonly</code>)</span>
            </label>

            <div className="dialog-section__note" style={{ margin: '0.4rem 0 0.8rem 0' }}>
              {gdriveReadOnlyExisting ? (
                <>
                  Requests read-only access (<code>drive.readonly</code>) so Aria can stream existing folders
                  and shortcuts uploaded via Google Drive Desktop (using <code>_aria_index/</code>) without
                  creating duplicate folders. Uploads and deletions are disabled for this target.
                </>
              ) : (
                <>
                  Connects directly to your Google Drive using OAuth 2.0 PKCE. Aria only requests
                  permission (<code>drive.file</code>) for files it creates inside your personal{' '}
                  <code>/{gdriveFolderName.trim() || 'Aria'}</code> folder.
                </>
              )}
            </div>

            <div style={{ margin: '0.4rem 0 0.8rem 0' }}>
              <button
                type="button"
                className="text-button"
                style={{
                  fontSize: '0.82rem',
                  opacity: 0.8,
                  textDecoration: 'underline',
                  background: 'none',
                  border: 'none',
                  cursor: 'pointer',
                  padding: 0,
                  color: 'inherit',
                }}
                onClick={() => setShowAdvancedGdrive((prev) => !prev)}
              >
                {showAdvancedGdrive ? '▾ Hide Advanced OAuth Settings' : '▸ Advanced OAuth Settings (Custom Client ID)'}
              </button>
            </div>

            {showAdvancedGdrive ? (
              <div
                style={{
                  display: 'grid',
                  gap: '0.75rem',
                  padding: '0.75rem',
                  background: 'rgba(255, 255, 255, 0.03)',
                  borderRadius: '6px',
                  marginBottom: '0.8rem',
                }}
              >
                <div className="field-stack">
                  <label className="field-label" htmlFor="gdrive-client-id">
                    Custom Google OAuth Client ID (Optional)
                  </label>
                  <input
                    id="gdrive-client-id"
                    type="text"
                    placeholder="Leave empty to use built-in Aria Desktop Client ID"
                    value={gdriveClientId}
                    onChange={(e) => setGdriveClientId(e.target.value)}
                  />
                </div>
                <div className="field-stack">
                  <label className="field-label" htmlFor="gdrive-client-secret">
                    Custom Client Secret (Optional)
                  </label>
                  <input
                    id="gdrive-client-secret"
                    type="password"
                    placeholder="Optional (injected at build time if configured)"
                    value={gdriveClientSecret}
                    onChange={(e) => setGdriveClientSecret(e.target.value)}
                  />
                </div>
              </div>
            ) : null}

            {!gdriveAuthUrl ? (
              <div style={{ marginTop: '1.2rem', display: 'flex', justifyContent: 'flex-end', gap: '0.6rem' }}>
                <button className="ghost-button" onClick={onClose} type="button">
                  Cancel
                </button>
                <button
                  disabled={submitting || !name.trim()}
                  onClick={() => void handleStartGdriveAuth()}
                  type="button"
                >
                  {submitting ? 'Starting Auth Server...' : 'Sign in with Google'}
                </button>
              </div>
            ) : (
              <div style={{ display: 'grid', gap: '0.8rem', marginTop: '1rem' }}>
                {authStatusMessage ? (
                  <div
                    style={{
                      padding: '0.6rem 0.8rem',
                      borderRadius: '6px',
                      background: 'rgba(76, 175, 80, 0.15)',
                      color: '#81c784',
                      fontSize: '0.85rem',
                      fontWeight: 500,
                    }}
                  >
                    {authStatusMessage}
                  </div>
                ) : (
                  <p className="dialog-section__note">
                    A browser window was launched for Google login. Complete authentication in your browser,
                    and Aria will automatically save the target. You can also click "Confirm Authorization & Save" below.
                  </p>
                )}
                <div style={{ display: 'flex', gap: '0.6rem', alignItems: 'center', flexWrap: 'wrap' }}>
                  <button
                    type="button"
                    className="ghost-button"
                    onClick={() => {
                      if (gdriveAuthUrl) {
                        void openUrl(gdriveAuthUrl);
                      }
                    }}
                  >
                    Open Browser Window
                  </button>
                  <button
                    type="button"
                    className="ghost-button"
                    onClick={() => {
                      if (gdriveAuthUrl) {
                        void copyToClipboard(gdriveAuthUrl);
                        setCopiedAuthUrl(true);
                        setTimeout(() => setCopiedAuthUrl(false), 3000);
                      }
                    }}
                  >
                    {copiedAuthUrl ? '✓ Link Copied!' : 'Copy Login Link'}
                  </button>
                </div>
                <div style={{ display: 'flex', justifyContent: 'flex-end', gap: '0.6rem', marginTop: '0.4rem' }}>
                  <button className="ghost-button" onClick={onClose} type="button">
                    Cancel
                  </button>
                  <button
                    disabled={submitting || !name.trim()}
                    onClick={() => void handleCompleteGdriveAuth()}
                    type="button"
                  >
                    {submitting ? 'Saving Target...' : 'Confirm Authorization & Save'}
                  </button>
                </div>
              </div>
            )}
          </>
        ) : (
          <div style={{ marginTop: '1.2rem', display: 'flex', justifyContent: 'flex-end', gap: '0.6rem' }}>
            <button className="ghost-button" onClick={onClose} type="button">
              Cancel
            </button>
            <button disabled={submitting} onClick={() => void handleSaveManual()} type="button">
              {submitting ? 'Saving...' : 'Save Remote Target'}
            </button>
          </div>
        )}
      </div>
    </div>
  );
}

type EditRemoteDialogProps = {
  target: RemoteTarget;
  onClose: () => void;
  onSaved: (targets: RemoteTarget[]) => void;
};

function EditRemoteDialog({ target, onClose, onSaved }: EditRemoteDialogProps) {
  const [name, setName] = useState(target.name);
  const [storageLimitGb, setStorageLimitGb] = useState(
    target.storageLimitBytes ? String(Math.round((target.storageLimitBytes / (1024 * 1024 * 1024)) * 100) / 100) : ''
  );
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const initialCfg = useMemo(() => {
    try {
      return JSON.parse(target.configJson || '{}');
    } catch {
      return {};
    }
  }, [target.configJson]);

  // Filesystem config
  const [fsRootPath, setFsRootPath] = useState(initialCfg.path || initialCfg.rootPath || initialCfg.root_path || '');

  // WebDAV config
  const [webdavUrl, setWebdavUrl] = useState(initialCfg.url || '');
  const [webdavUsername, setWebdavUsername] = useState(initialCfg.username || '');
  const [webdavPassword, setWebdavPassword] = useState(initialCfg.password || '');

  // SMB config
  const [smbSharePath, setSmbSharePath] = useState(
    initialCfg.sharePath || initialCfg.share_path || (initialCfg.server && initialCfg.share ? `\\\\${initialCfg.server}\\${initialCfg.share}` : '')
  );
  const [smbUsername, setSmbUsername] = useState(initialCfg.username || '');
  const [smbPassword, setSmbPassword] = useState(initialCfg.password || '');
  const [smbDomain, setSmbDomain] = useState(initialCfg.domain || '');

  // Google Drive config
  const [gdriveFolderName, setGdriveFolderName] = useState(initialCfg.rootFolderName || 'Aria');
  const [gdriveFolderId, setGdriveFolderId] = useState(initialCfg.rootFolderId || '');
  const isReadOnlyGdrive = initialCfg.scope === 'driveReadonly';

  async function handleSave() {
    if (!name.trim()) {
      setError('Please provide a name for this remote target');
      return;
    }

    let updatedCfg = { ...initialCfg };

    if (target.backendType === 'filesystem') {
      if (!fsRootPath.trim()) {
        setError('Please enter a root directory path.');
        return;
      }
      updatedCfg.path = fsRootPath.trim();
    } else if (target.backendType === 'google_drive') {
      const folder = gdriveFolderName.trim() || 'Aria';
      updatedCfg.rootFolderName = folder;
      const trimmedFolderId = gdriveFolderId.trim();
      if (trimmedFolderId) {
        updatedCfg.rootFolderId = trimmedFolderId;
      } else {
        delete updatedCfg.rootFolderId;
      }
    } else if (target.backendType === 'web_dav') {
      if (!webdavUrl.trim()) {
        setError('Please enter the WebDAV server URL.');
        return;
      }
      updatedCfg.url = webdavUrl.trim();
      updatedCfg.username = webdavUsername.trim() || undefined;
      updatedCfg.password = webdavPassword.trim() || undefined;
    } else if (target.backendType === 'smb') {
      if (!smbSharePath.trim()) {
        setError('Please enter the SMB share path.');
        return;
      }
      const raw = smbSharePath.trim();
      const clean = raw.replace(/^smb:\/\//i, '').replace(/^[/\\]+/, '');
      const slashIndex = clean.search(/[/\\]/);
      const server = slashIndex !== -1 ? clean.slice(0, slashIndex) : clean;
      const share = slashIndex !== -1 ? clean.slice(slashIndex + 1).replace(/[/\\]+$/, '') : '';

      updatedCfg.server = server;
      updatedCfg.share = share;
      updatedCfg.sharePath = raw;
      updatedCfg.username = smbUsername.trim() || undefined;
      updatedCfg.password = smbPassword.trim() || undefined;
      updatedCfg.domain = smbDomain.trim() || undefined;
    }

    const parsedLimit = parseStorageLimitGb(storageLimitGb);
    if (!parsedLimit.ok) {
      setError(parsedLimit.error);
      return;
    }
    const limitBytes = parsedLimit.bytes;

    const updatedTarget: RemoteTarget = {
      ...target,
      name: name.trim(),
      storageLimitBytes: limitBytes,
      configJson: JSON.stringify(updatedCfg),
    };

    setError(null);
    setSubmitting(true);
    try {
      const updatedTargets = await saveRemoteTarget(updatedTarget);
      onSaved(updatedTargets);
      onClose();
    } catch (err) {
      setError(String(err));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <div className="dialog-backdrop" onClick={onClose} role="presentation">
      <div
        aria-labelledby="edit-remote-dialog-title"
        aria-modal="true"
        className="dialog-card"
        onClick={(event) => event.stopPropagation()}
        role="dialog"
      >
        <div className="dialog-card__header">
          <div>
            <p className="section-card__eyebrow">Remote</p>
            <h3 id="edit-remote-dialog-title">Edit Remote Target</h3>
          </div>
          <button className="ghost-button" onClick={onClose} type="button">
            Close
          </button>
        </div>

        {error ? (
          <div className="error-banner" style={{ marginBottom: '1rem' }}>
            {error}
          </div>
        ) : null}

        <div className="field-stack">
          <label className="field-label" htmlFor="edit-provider-readonly">
            Storage Provider
          </label>
          <input
            id="edit-provider-readonly"
            type="text"
            disabled
            value={formatBackendLabel(target.backendType)}
            style={{ opacity: 0.7 }}
          />
        </div>

        <div className="field-stack">
          <label className="field-label" htmlFor="edit-target-name-input">
            Target Name
          </label>
          <input
            id="edit-target-name-input"
            type="text"
            placeholder="e.g. Google Drive, Synology NAS"
            value={name}
            onChange={(e) => setName(e.target.value)}
          />
        </div>

        <div className="field-stack">
          <label className="field-label" htmlFor="edit-storage-limit-input">
            Optional Storage Limit (GB)
          </label>
          <input
            id="edit-storage-limit-input"
            type="number"
            placeholder="e.g. 50 (leave empty for unlimited)"
            value={storageLimitGb}
            onChange={(e) => setStorageLimitGb(e.target.value)}
          />
        </div>

        {target.backendType === 'google_drive' ? (
          <>
            <div className="field-stack">
              <label className="field-label" htmlFor="edit-gdrive-folder-name">
                Drive Folder or Shortcut Name
              </label>
              <input
                id="edit-gdrive-folder-name"
                type="text"
                placeholder="Aria"
                value={gdriveFolderName}
                onChange={(e) => setGdriveFolderName(e.target.value)}
              />
              <div style={{ fontSize: '0.75rem', color: 'var(--muted)', marginTop: '0.2rem' }}>
                Folder or shortcut name in Google Drive (default: "Aria").
              </div>
            </div>

            <div className="field-stack">
              <label className="field-label" htmlFor="edit-gdrive-folder-id">
                Drive Folder ID or URL (Optional)
              </label>
              <input
                id="edit-gdrive-folder-id"
                type="text"
                placeholder="Optional — paste a Google Drive folder URL or ID"
                value={gdriveFolderId}
                onChange={(e) => setGdriveFolderId(e.target.value)}
              />
              <div style={{ fontSize: '0.75rem', color: 'var(--muted)', marginTop: '0.2rem' }}>
                When set, overrides folder name lookup.
              </div>
            </div>

            <div className="dialog-section__note" style={{ margin: '0.4rem 0 0.8rem 0' }}>
              ✓ Google Drive OAuth connection is active (scope:{' '}
              <code>{isReadOnlyGdrive ? 'drive.readonly' : 'drive.file'}</code>). Changing the folder
              name or Folder ID will not require signing in again; to switch OAuth scopes, remove and
              re-add the target.
            </div>
          </>
        ) : null}

        {target.backendType === 'filesystem' ? (
          <div className="field-stack">
            <label className="field-label" htmlFor="edit-fs-root-input">
              Root Directory Path
            </label>
            <input
              id="edit-fs-root-input"
              type="text"
              placeholder="e.g. D:\CloudSync\Aria or \\server\mount"
              value={fsRootPath}
              onChange={(e) => setFsRootPath(e.target.value)}
            />
          </div>
        ) : null}

        {target.backendType === 'web_dav' ? (
          <>
            <div className="field-stack">
              <label className="field-label" htmlFor="edit-webdav-url-input">
                WebDAV URL
              </label>
              <input
                id="edit-webdav-url-input"
                type="text"
                placeholder="e.g. https://nas.local:5006/music"
                value={webdavUrl}
                onChange={(e) => setWebdavUrl(e.target.value)}
              />
            </div>
            <div className="field-stack">
              <label className="field-label" htmlFor="edit-webdav-user-input">
                Username
              </label>
              <input
                id="edit-webdav-user-input"
                type="text"
                value={webdavUsername}
                onChange={(e) => setWebdavUsername(e.target.value)}
              />
            </div>
            <div className="field-stack">
              <label className="field-label" htmlFor="edit-webdav-pass-input">
                Password
              </label>
              <input
                id="edit-webdav-pass-input"
                type="password"
                placeholder={initialCfg.hasPassword ? 'Leave blank to keep saved password' : ''}
                value={webdavPassword}
                onChange={(e) => setWebdavPassword(e.target.value)}
              />
            </div>
          </>
        ) : null}

        {target.backendType === 'smb' ? (
          <>
            <div className="field-stack">
              <label className="field-label" htmlFor="edit-smb-share-input">
                SMB Share Path (UNC)
              </label>
              <input
                id="edit-smb-share-input"
                type="text"
                placeholder="e.g. \\192.168.1.100\Music"
                value={smbSharePath}
                onChange={(e) => setSmbSharePath(e.target.value)}
              />
            </div>
            <div className="field-stack">
              <label className="field-label" htmlFor="edit-smb-user-input">
                Username (Optional)
              </label>
              <input
                id="edit-smb-user-input"
                type="text"
                placeholder="username"
                value={smbUsername}
                onChange={(e) => setSmbUsername(e.target.value)}
              />
            </div>
            <div className="field-stack">
              <label className="field-label" htmlFor="edit-smb-pass-input">
                Password
              </label>
              <input
                id="edit-smb-pass-input"
                type="password"
                placeholder={initialCfg.hasPassword ? 'Leave blank to keep saved password' : ''}
                value={smbPassword}
                onChange={(e) => setSmbPassword(e.target.value)}
              />
            </div>
            <div className="field-stack">
              <label className="field-label" htmlFor="edit-smb-domain-input">
                Domain / Workgroup (Optional)
              </label>
              <input
                id="edit-smb-domain-input"
                type="text"
                placeholder="WORKGROUP"
                value={smbDomain}
                onChange={(e) => setSmbDomain(e.target.value)}
              />
            </div>
          </>
        ) : null}

        <div style={{ marginTop: '1.2rem', display: 'flex', justifyContent: 'flex-end', gap: '0.6rem' }}>
          <button className="ghost-button" onClick={onClose} type="button">
            Cancel
          </button>
          <button disabled={submitting || !name.trim()} onClick={() => void handleSave()} type="button">
            {submitting ? 'Saving...' : 'Save Changes'}
          </button>
        </div>
      </div>
    </div>
  );
}
