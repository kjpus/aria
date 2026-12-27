import { SectionCard } from '../../components/SectionCard';
import type {
  LibraryRootMode,
  LibraryRootUpdate,
  LibrarySnapshot,
} from '../../types/aria';

type LibraryPanelProps = {
  library: LibrarySnapshot;
  exportingRootPath?: string | null;
  onAddDirectory: () => void;
  onImportFolder: () => void;
  onClearLibrary: () => void;
  onRemoveRoot: (path: string) => void;
  onRefreshRoot: (path: string) => void;
  onFullRescanRoot: (path: string) => void;
  onExportRootIndex: (path: string) => void;
  onUpdateRoot: (update: LibraryRootUpdate) => void;
  onSwitchRootMode: (path: string, mode: LibraryRootMode) => void;
  onRescanAll: () => void;
  onFullRescanAll: () => void;
  collapsible?: boolean;
  collapsed?: boolean;
  onCollapsedChange?: (collapsed: boolean) => void;
};

function formatIndexUpdatedAt(iso: string | null): string | null {
  if (!iso) {
    return null;
  }
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) {
    return iso;
  }
  return date.toLocaleString(undefined, {
    month: 'short',
    day: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  });
}

export function LibraryPanel({
  library,
  exportingRootPath = null,
  onAddDirectory,
  onImportFolder,
  onClearLibrary,
  onRemoveRoot,
  onRefreshRoot,
  onFullRescanRoot,
  onExportRootIndex,
  onUpdateRoot,
  onSwitchRootMode,
  onRescanAll,
  onFullRescanAll,
  collapsible = false,
  collapsed,
  onCollapsedChange,
}: LibraryPanelProps) {
  const hasLocalScanRoot = library.roots.some((root) => root.mode === 'localScan');

  return (
    <SectionCard
      collapsed={collapsed}
      collapsible={collapsible}
      eyebrow="Library"
      onCollapsedChange={onCollapsedChange}
      title="Classical collection"
    >
      <div className="inline-actions library-panel__actions">
        <button disabled={library.isScanning} onClick={onAddDirectory} type="button">
          Add directory
        </button>
        <button
          className="ghost-button"
          disabled={library.isScanning || !hasLocalScanRoot}
          onClick={onImportFolder}
          title="Import a new or updated subfolder inside an existing local library directory without rescanning the entire root"
          type="button"
        >
          Import folder
        </button>
        <button
          className="ghost-button"
          disabled={library.isScanning || library.roots.length === 0}
          onClick={onRescanAll}
          title="Incrementally scan local directories for new, modified, or removed files and refresh portable indexes"
          type="button"
        >
          {library.isScanning ? 'Scanning...' : 'Rescan all'}
        </button>
        {hasLocalScanRoot ? (
          <button
            className="ghost-button"
            disabled={library.isScanning}
            onClick={onFullRescanAll}
            title="Force re-reading tags and artwork for every audio file across all local directories"
            type="button"
          >
            Full rescan all
          </button>
        ) : null}
        <button
          className="ghost-button ghost-button--danger"
          disabled={library.isScanning || (library.roots.length === 0 && library.tracks.length === 0)}
          onClick={onClearLibrary}
          type="button"
        >
          Clear library
        </button>
      </div>

      <div className="metrics-grid">
        <div>
          <span>Directories</span>
          <strong>{library.roots.length}</strong>
        </div>
        <div>
          <span>Albums</span>
          <strong>
            {
              new Set(
                library.tracks.map((track) => track.mappedFields.album?.[0] ?? track.path),
              ).size
            }
          </strong>
        </div>
        <div>
          <span>Tracks</span>
          <strong>{library.tracks.length}</strong>
        </div>
      </div>

      <ul className="root-list root-list--directories">
        {library.roots.length === 0 ? (
          <li className="empty-state">No library directories yet.</li>
        ) : (
          library.roots.map((root) => {
            const isIndexed = root.mode === 'portableIndex';
            const isExporting = exportingRootPath === root.path;
            const updatedLabel = formatIndexUpdatedAt(root.indexUpdatedAt);
            const busy = library.isScanning || isExporting;

            return (
              <li className="root-item" key={root.path}>
                <div className="root-item__info">
                  <span className="root-item__path">{root.path}</span>
                  <div className="root-item__meta">
                    <span
                      className={`pane-chip root-item__badge${isIndexed ? ' root-item__badge--indexed' : ''}`}
                    >
                      {isIndexed ? 'Portable index' : 'Local scan'}
                    </span>
                    {updatedLabel ? (
                      <span
                        className="root-item__timestamp"
                        title={root.indexUpdatedAt ?? undefined}
                      >
                        Index: {updatedLabel}
                      </span>
                    ) : null}
                    {!isIndexed ? (
                      <label className="root-item__toggle">
                        <input
                          checked={root.exportIndex}
                          disabled={busy}
                          onChange={(event) =>
                            onUpdateRoot({
                              path: root.path,
                              exportIndex: event.target.checked,
                            })
                          }
                          type="checkbox"
                        />
                        <span>Auto-export index</span>
                      </label>
                    ) : null}
                  </div>
                </div>

                <div className="root-item__actions">
                  <button
                    className="ghost-button"
                    disabled={busy}
                    onClick={() => onRefreshRoot(root.path)}
                    title={
                      isIndexed
                        ? 'Re-import tracks from _aria_index/index.json.gz without scanning audio files'
                        : 'Incrementally scan this directory for new, modified, or removed audio files'
                    }
                    type="button"
                  >
                    {isIndexed ? 'Refresh index' : 'Rescan'}
                  </button>
                  {!isIndexed ? (
                    <button
                      className="ghost-button"
                      disabled={busy}
                      onClick={() => onFullRescanRoot(root.path)}
                      title="Force re-reading tags and artwork for every audio file in this directory"
                      type="button"
                    >
                      Full rescan
                    </button>
                  ) : null}
                  {!isIndexed ? (
                    <button
                      className="ghost-button"
                      disabled={busy}
                      onClick={() => onExportRootIndex(root.path)}
                      title="Write _aria_index/index.json.gz and deduplicated cover art into this directory"
                      type="button"
                    >
                      {isExporting ? 'Exporting...' : 'Export index'}
                    </button>
                  ) : null}
                  <button
                    className="ghost-button"
                    disabled={busy}
                    onClick={() =>
                      onSwitchRootMode(
                        root.path,
                        isIndexed ? 'localScan' : 'portableIndex',
                      )
                    }
                    title={
                      isIndexed
                        ? 'Switch this directory to scan audio files directly on disk'
                        : 'Switch this directory to read _aria_index without scanning audio files'
                    }
                    type="button"
                  >
                    {isIndexed ? 'Scan locally' : 'Use index'}
                  </button>
                  <button
                    className="ghost-button"
                    disabled={busy}
                    onClick={() => onRemoveRoot(root.path)}
                    type="button"
                  >
                    Remove
                  </button>
                </div>
              </li>
            );
          })
        )}
      </ul>
    </SectionCard>
  );
}
