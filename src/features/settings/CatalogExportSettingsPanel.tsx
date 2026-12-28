import { useEffect, useState } from 'react';
import { SectionCard } from '../../components/SectionCard';
import {
  exportCatalogNow,
  getDefaultCatalogExportDir,
  openDirectory,
  pickDirectory,
  updateCatalogExportSettings,
} from '../../lib/aria';
import type { CatalogExportSettings } from '../../types/aria';

type CatalogExportSettingsPanelProps = {
  catalogExport?: CatalogExportSettings;
  isAndroid?: boolean;
  onCatalogExportChange?: (settings: CatalogExportSettings) => void;
  collapsible?: boolean;
  collapsed?: boolean;
  onCollapsedChange?: (collapsed: boolean) => void;
};

const DEFAULT_CATALOG_EXPORT_SETTINGS: CatalogExportSettings = {
  enabled: false,
  exportDir: '',
  autoExport: true,
  includeMarkdown: true,
  includeJson: true,
  includePlaylists: true,
  lastExportedAt: null,
  lastExportAlbumCount: 0,
  lastExportTrackCount: 0,
  lastExportPlaylistCount: 0,
};

const MCP_SNIPPET = `{
  "mcpServers": {
    "aria-library": {
      "command": "aria-mcp",
      "args": []
    }
  }
}`;

export function CatalogExportSettingsPanel({
  catalogExport,
  isAndroid = false,
  onCatalogExportChange,
  collapsible = false,
  collapsed,
  onCollapsedChange,
}: CatalogExportSettingsPanelProps) {
  const incoming: CatalogExportSettings = {
    ...DEFAULT_CATALOG_EXPORT_SETTINGS,
    ...(catalogExport ?? {}),
  };

  const [draft, setDraft] = useState<CatalogExportSettings>(incoming);
  const [defaultDir, setDefaultDir] = useState<string>('');
  const [isSaving, setIsSaving] = useState(false);
  const [isExporting, setIsExporting] = useState(false);
  const [showMcpGuide, setShowMcpGuide] = useState(false);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);

  useEffect(() => {
    setDraft({
      ...DEFAULT_CATALOG_EXPORT_SETTINGS,
      ...(catalogExport ?? {}),
    });
  }, [catalogExport]);

  useEffect(() => {
    getDefaultCatalogExportDir()
      .then((dir) => setDefaultDir(dir))
      .catch(() => setDefaultDir(''));
  }, []);

  if (isAndroid) {
    return null;
  }

  const effectiveDir = draft.exportDir.trim() || defaultDir;
  const hasUnsavedChanges =
    draft.enabled !== incoming.enabled ||
    draft.exportDir.trim() !== incoming.exportDir.trim() ||
    draft.autoExport !== incoming.autoExport ||
    draft.includeMarkdown !== incoming.includeMarkdown ||
    draft.includeJson !== incoming.includeJson ||
    draft.includePlaylists !== incoming.includePlaylists;

  const formattedLastExport = incoming.lastExportedAt
    ? new Date(incoming.lastExportedAt).toLocaleString()
    : null;

  const summaryStatus = formattedLastExport
    ? `Last exported ${formattedLastExport} • ${incoming.lastExportAlbumCount} albums, ${incoming.lastExportTrackCount} tracks, ${incoming.lastExportPlaylistCount} playlists`
    : 'Not exported yet • Contains metadata only (zero API keys, credentials, or app settings).';

  async function persist(next: CatalogExportSettings, message: string) {
    setIsSaving(true);
    setErrorMessage(null);
    setStatusMessage(null);
    try {
      const updated = await updateCatalogExportSettings(next);
      const saved = updated.catalogExport ?? next;
      setDraft(saved);
      onCatalogExportChange?.(saved);
      setStatusMessage(message);
    } catch (err) {
      setErrorMessage(String(err));
    } finally {
      setIsSaving(false);
    }
  }

  async function handlePickFolder() {
    setErrorMessage(null);
    try {
      const picked = await pickDirectory();
      if (picked) {
        setDraft((prev) => ({ ...prev, exportDir: picked }));
      }
    } catch (err) {
      setErrorMessage(String(err));
    }
  }

  async function handleExportNow() {
    if (collapsed) {
      onCollapsedChange?.(false);
    }
    setIsExporting(true);
    setErrorMessage(null);
    setStatusMessage(null);
    try {
      if (hasUnsavedChanges) {
        const updated = await updateCatalogExportSettings(draft);
        if (updated.catalogExport) {
          setDraft(updated.catalogExport);
          onCatalogExportChange?.(updated.catalogExport);
        }
      }
      const result = await exportCatalogNow(draft.exportDir.trim() || null);
      const nextSettings: CatalogExportSettings = {
        ...draft,
        exportDir: result.exportDir,
        lastExportedAt: result.generatedAt,
        lastExportAlbumCount: result.albumCount,
        lastExportTrackCount: result.trackCount,
        lastExportPlaylistCount: result.playlistCount,
      };
      setDraft(nextSettings);
      onCatalogExportChange?.(nextSettings);
      setStatusMessage(
        `Exported ${result.filesWritten.join(', ')} (${result.albumCount} albums, ${result.trackCount} tracks) to ${result.exportDir}.`,
      );
    } catch (err) {
      setErrorMessage(String(err));
    } finally {
      setIsExporting(false);
    }
  }

  async function handleOpenFolder() {
    if (!effectiveDir) {
      return;
    }
    try {
      await openDirectory(effectiveDir);
    } catch (err) {
      setErrorMessage(String(err));
    }
  }

  async function handleCopyMcpSnippet() {
    try {
      await navigator.clipboard.writeText(MCP_SNIPPET);
      setStatusMessage('Copied aria-mcp configuration snippet to clipboard.');
    } catch {
      setStatusMessage('Select and copy the MCP snippet below.');
    }
  }

  return (
    <SectionCard
      collapsed={collapsed}
      collapsible={collapsible}
      eyebrow="External AI Apps & MCP"
      onCollapsedChange={onCollapsedChange}
      title="Read-Only Catalog Export"
      actions={
        <div className="inline-actions">
          <button
            className="ghost-button"
            disabled={isExporting || (!draft.includeMarkdown && !draft.includeJson && !draft.includePlaylists)}
            onClick={() => void handleExportNow()}
            type="button"
          >
            {isExporting ? 'Exporting…' : 'Export Now'}
          </button>
          <button
            disabled={isSaving}
            onClick={() => void persist(draft, 'Catalog export settings saved.')}
            type="button"
          >
            {isSaving
              ? 'Saving…'
              : hasUnsavedChanges
                ? 'Save Export Settings *'
                : 'Save Export Settings'}
          </button>
        </div>
      }
    >
      <p className="panel-copy">
        Automatically write clean, read-only classical catalog files (<code>aria-catalog.md</code>,{' '}
        <code>aria-catalog.json</code>, <code>aria-playlists.md</code>) to a dedicated folder so you
        can safely connect your library to Gemini Desktop App (Connected Folders or Drive Gems),
        ChatGPT, or Claude without exposing <code>aria.sqlite3</code> or credentials.
      </p>

      <div className="device-chip">
        <strong>{draft.enabled ? 'Auto-Export Enabled' : 'Auto-Export Off (Manual Export Ready)'}</strong>
        <span>{summaryStatus}</span>
      </div>

      {statusMessage ? <p className="ai-settings__status">{statusMessage}</p> : null}
      {errorMessage ? <p className="ai-settings__error">{errorMessage}</p> : null}

      <div className="ai-settings__grid">
        <div className="field-stack">
          <label className="checkbox-row">
            <input
              checked={draft.enabled}
              onChange={(event) => {
                const next = {
                  ...draft,
                  enabled: event.target.checked,
                  exportDir: draft.exportDir.trim() || defaultDir,
                };
                setDraft(next);
                void persist(
                  next,
                  event.target.checked
                    ? 'Read-only catalog export enabled.'
                    : 'Read-only catalog export disabled.',
                );
              }}
              type="checkbox"
            />
            <span>Enable automatic read-only catalog export</span>
          </label>

          <label className="checkbox-row">
            <input
              checked={draft.autoExport}
              disabled={!draft.enabled}
              onChange={(event) =>
                setDraft((prev) => ({ ...prev, autoExport: event.target.checked }))
              }
              type="checkbox"
            />
            <span>Auto-refresh after library scans, tag edits, and playlist changes</span>
          </label>
        </div>

        <div className="field-stack">
          <span className="field-label">Included Files</span>
          <label className="checkbox-row">
            <input
              checked={draft.includeMarkdown}
              onChange={(event) =>
                setDraft((prev) => ({ ...prev, includeMarkdown: event.target.checked }))
              }
              type="checkbox"
            />
            <span>
              Markdown catalog (<code>aria-catalog.md</code> + automatic ≤350 KB{' '}
              <code>shards/</code> for large libraries)
            </span>
          </label>
          <label className="checkbox-row">
            <input
              checked={draft.includeJson}
              onChange={(event) =>
                setDraft((prev) => ({ ...prev, includeJson: event.target.checked }))
              }
              type="checkbox"
            />
            <span>Structured JSON (<code>aria-catalog.json</code>)</span>
          </label>
          <label className="checkbox-row">
            <input
              checked={draft.includePlaylists}
              onChange={(event) =>
                setDraft((prev) => ({ ...prev, includePlaylists: event.target.checked }))
              }
              type="checkbox"
            />
            <span>Playlists summary (<code>aria-playlists.md</code>)</span>
          </label>
        </div>
      </div>

      <div className="field-stack">
        <label className="field-label" htmlFor="catalog-export-dir">
          Export Folder (add this folder to Gemini Connected Folders or sync it to Google Drive)
        </label>
        <div className="ai-settings__model-row">
          <input
            id="catalog-export-dir"
            onChange={(event) =>
              setDraft((prev) => ({ ...prev, exportDir: event.target.value }))
            }
            placeholder={defaultDir || 'Default Aria catalog-export folder'}
            type="text"
            value={draft.exportDir}
          />
          <button
            className="ghost-button"
            onClick={() => void handlePickFolder()}
            type="button"
          >
            Choose Folder…
          </button>
          {defaultDir && draft.exportDir.trim() !== defaultDir ? (
            <button
              className="ghost-button"
              onClick={() => setDraft((prev) => ({ ...prev, exportDir: defaultDir }))}
              type="button"
            >
              Use Default
            </button>
          ) : null}
          {effectiveDir ? (
            <button
              className="ghost-button"
              onClick={() => void handleOpenFolder()}
              type="button"
            >
              Open Folder
            </button>
          ) : null}
        </div>
      </div>

      <div className="ai-settings__footer-row">
        <button
          className="ghost-button"
          onClick={() => setShowMcpGuide((open) => !open)}
          type="button"
        >
          {showMcpGuide ? 'Hide Live MCP Server Guide' : 'Live MCP Server Setup (aria-mcp)'}
        </button>
        <span className="ai-settings__hint">
          For large libraries in Gemini CLI, Antigravity, or Claude Desktop, use the read-only{' '}
          <code>aria-mcp</code> binary.
        </span>
      </div>

      {showMcpGuide ? (
        <div className="ai-settings__advanced">
          <div className="ai-settings__prompt-header">
            <span className="field-label">Read-Only MCP Server Config (Gemini CLI / Claude Desktop / Antigravity)</span>
            <button
              className="ghost-button ai-settings__clear-prompt"
              onClick={() => void handleCopyMcpSnippet()}
              type="button"
            >
              Copy JSON
            </button>
          </div>
          <pre className="catalog-export__code">{MCP_SNIPPET}</pre>
          <span className="ai-settings__hint">
            Build with <code>cargo build --release -p aria-mcp</code> and point{' '}
            <code>command</code> to the built <code>aria-mcp</code> binary. It opens{' '}
            <code>aria.sqlite3</code> strictly read-only and never exposes credentials or API keys.
          </span>
        </div>
      ) : null}
    </SectionCard>
  );
}
