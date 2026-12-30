import { useEffect, useState, type ReactNode } from 'react';
import { SectionCard } from '../../components/SectionCard';
import type {
  CatalogRule,
  LibraryFieldMapping,
  LibraryRootMode,
  LibraryRootUpdate,
  LibrarySnapshot,
  OutputDeviceSnapshot,
  PlaybackPreferences,
  SettingsSnapshot,
  ThemePreference,
} from '../../types/aria';
import { CatalogRulesPanel } from '../library/CatalogRulesPanel';
import { FieldMappingsPanel } from '../library/FieldMappingsPanel';
import { LibraryPanel } from '../library/LibraryPanel';
import { PlaybackSettingsPanel } from './PlaybackSettingsPanel';
import { RemoteSettingsPanel } from './RemoteSettingsPanel';
import { SettingsPanel } from './SettingsPanel';
import { AiNotesSettingsPanel } from './AiNotesSettingsPanel';
import { CatalogExportSettingsPanel } from './CatalogExportSettingsPanel';
import { DiagnosticLogsPanel } from './DiagnosticLogsPanel';
import {
  fieldMappingFormatLabel,
  normalizeFieldMappingFormat,
  type FieldMappingFormat,
} from '../../lib/field-mapping-presets';
import type { UiPreferences } from '../../lib/ui-preferences';

type SettingsCardKey =
  | 'library'
  | 'mappings'
  | 'catalogRules'
  | 'playback'
  | 'appearance'
  | 'aiNotes'
  | 'catalogExport'
  | 'remoteTargets'
  | 'remoteCache'
  | 'diagnosticLogs';

const ALL_SETTINGS_CARD_KEYS: SettingsCardKey[] = [
  'library',
  'mappings',
  'catalogRules',
  'playback',
  'appearance',
  'aiNotes',
  'catalogExport',
  'remoteTargets',
  'remoteCache',
  'diagnosticLogs',
];

const COLLAPSED_CARDS_STORAGE_KEY = 'aria_settings_collapsed_cards_v1';

function loadCollapsedSettingsCards(): Set<SettingsCardKey> {
  try {
    const raw = localStorage.getItem(COLLAPSED_CARDS_STORAGE_KEY);
    if (!raw) {
      return new Set();
    }
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) {
      return new Set();
    }
    const validKeys = new Set<string>(ALL_SETTINGS_CARD_KEYS);
    return new Set(
      parsed.filter((key): key is SettingsCardKey => typeof key === 'string' && validKeys.has(key)),
    );
  } catch {
    return new Set();
  }
}

function saveCollapsedSettingsCards(collapsedCards: Set<SettingsCardKey>): void {
  try {
    localStorage.setItem(COLLAPSED_CARDS_STORAGE_KEY, JSON.stringify([...collapsedCards]));
  } catch {
    // Ignore storage quota or private mode errors
  }
}

type SettingsPaneProps = {
  library: LibrarySnapshot;
  currentOutputDevice: OutputDeviceSnapshot;
  outputDevices: OutputDeviceSnapshot[];
  draftMappings: LibraryFieldMapping[];
  draftCatalogRules: CatalogRule[];
  selectedMappingFormat: FieldMappingFormat;
  settings: SettingsSnapshot;
  uiPrefs: UiPreferences;
  onUiPrefsChange: (prefs: UiPreferences) => void;
  remoteTargets: import('../../types/aria').RemoteTarget[];
  onRemoteTargetsChange: (targets: import('../../types/aria').RemoteTarget[]) => void;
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
  onAddField: (format: FieldMappingFormat) => void;
  onAddCatalogRule: () => void;
  onRemoveField: (format: FieldMappingFormat, index: number) => void;
  onRemoveCatalogRule: (index: number) => void;
  onSelectMappingFormat: (format: FieldMappingFormat) => void;
  onUpdateField: (
    format: FieldMappingFormat,
    index: number,
    patch: Partial<LibraryFieldMapping>,
  ) => void;
  onUpdateCatalogRule: (index: number, patch: Partial<CatalogRule>) => void;
  onSaveMappings: () => void;
  onSaveCatalogRules: () => void;
  onThemeChange: (theme: ThemePreference) => void;
  onPlaybackPreferencesChange: (playback: PlaybackPreferences) => void;
  onAutoSyncOnStartupChange?: (enabled: boolean) => void;
  remoteStorageOnly?: boolean;
  onRemoteStorageOnlyChange?: (enabled: boolean) => void;
  onAndroidAutoTitleScrollChange?: (enabled: boolean) => void;
  onTonalityAnalysisChange?: (mode: import('../../types/aria').TonalityAnalysisMode) => void;
  onLoggingSettingsChange?: (settings: import('../../types/aria').LoggingSettings) => void;
  onAiNotesSettingsChange?: (settings: import('../../types/aria').AiNotesSettings) => void;
  onCatalogExportSettingsChange?: (
    settings: import('../../types/aria').CatalogExportSettings,
  ) => void;
  isAndroid?: boolean;
};

export function SettingsPane({
  library,
  currentOutputDevice,
  outputDevices,
  draftMappings,
  draftCatalogRules,
  selectedMappingFormat,
  settings,
  uiPrefs,
  onUiPrefsChange,
  remoteTargets,
  onRemoteTargetsChange,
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
  onAddField,
  onAddCatalogRule,
  onRemoveField,
  onRemoveCatalogRule,
  onSelectMappingFormat,
  onUpdateField,
  onUpdateCatalogRule,
  onSaveMappings,
  onSaveCatalogRules,
  onThemeChange,
  onPlaybackPreferencesChange,
  onAutoSyncOnStartupChange,
  remoteStorageOnly,
  onRemoteStorageOnlyChange,
  onAndroidAutoTitleScrollChange,
  onTonalityAnalysisChange,
  onLoggingSettingsChange,
  onAiNotesSettingsChange,
  onCatalogExportSettingsChange,
  isAndroid = false,
}: SettingsPaneProps) {
  const [isMappingsDialogOpen, setIsMappingsDialogOpen] = useState(false);
  const [isCatalogRulesDialogOpen, setIsCatalogRulesDialogOpen] = useState(false);
  const [collapsedCards, setCollapsedCards] = useState<Set<SettingsCardKey>>(() =>
    loadCollapsedSettingsCards(),
  );

  function setCardCollapsed(card: SettingsCardKey, isCollapsed: boolean) {
    setCollapsedCards((prev) => {
      const hasCard = prev.has(card);
      if (hasCard === isCollapsed) {
        return prev;
      }
      const next = new Set(prev);
      if (isCollapsed) {
        next.add(card);
      } else {
        next.delete(card);
      }
      saveCollapsedSettingsCards(next);
      return next;
    });
  }

  const allExpanded = collapsedCards.size === 0;

  function handleToggleAllCards() {
    const next = allExpanded ? new Set<SettingsCardKey>(ALL_SETTINGS_CARD_KEYS) : new Set<SettingsCardKey>();
    setCollapsedCards(next);
    saveCollapsedSettingsCards(next);
  }

  useEffect(() => {
    if (!isMappingsDialogOpen && !isCatalogRulesDialogOpen) {
      return undefined;
    }

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        setIsMappingsDialogOpen(false);
        setIsCatalogRulesDialogOpen(false);
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [isCatalogRulesDialogOpen, isMappingsDialogOpen]);

  const selectedFormatFieldCount = draftMappings.filter(
    (mapping) => normalizeFieldMappingFormat(mapping.format) === selectedMappingFormat,
  ).length;

  return (
    <div className="pane-stack settings-pane">
      <div className="settings-pane__toolbar">
        <button
          aria-expanded={allExpanded}
          className="ghost-button settings-pane__toggle-all"
          onClick={handleToggleAllCards}
          type="button"
        >
          {allExpanded ? 'Collapse all' : 'Expand all'}
        </button>
      </div>

      <div className="settings-grid">
        <LibraryPanel
          collapsed={collapsedCards.has('library')}
          collapsible
          exportingRootPath={exportingRootPath}
          library={library}
          onAddDirectory={onAddDirectory}
          onClearLibrary={onClearLibrary}
          onCollapsedChange={(isCollapsed) => setCardCollapsed('library', isCollapsed)}
          onExportRootIndex={onExportRootIndex}
          onFullRescanAll={onFullRescanAll}
          onFullRescanRoot={onFullRescanRoot}
          onImportFolder={onImportFolder}
          onRefreshRoot={onRefreshRoot}
          onRemoveRoot={onRemoveRoot}
          onRescanAll={onRescanAll}
          onSwitchRootMode={onSwitchRootMode}
          onUpdateRoot={onUpdateRoot}
        />
        <div className="pane-stack settings-pane__group">
          <SectionCard
            collapsed={collapsedCards.has('mappings')}
            collapsible
            eyebrow="Mappings"
            onCollapsedChange={(isCollapsed) => setCardCollapsed('mappings', isCollapsed)}
            title="Database fields"
            actions={
              <button
                className="ghost-button"
                onClick={() => setIsMappingsDialogOpen(true)}
                type="button"
              >
                Edit mappings
              </button>
            }
          >
            <p className="panel-copy">
              Choose which normalized fields Aria stores, then switch the dialog
              between common file formats to set source-tag priorities per format.
            </p>
            <div className="device-chip">
              <strong>
                {selectedFormatFieldCount} fields in {fieldMappingFormatLabel(selectedMappingFormat)}
              </strong>
              <span>Empty fields are allowed and multi-value tags are preserved.</span>
            </div>
          </SectionCard>

          <SectionCard
            collapsed={collapsedCards.has('catalogRules')}
            collapsible
            eyebrow="Catalog Rules"
            onCollapsedChange={(isCollapsed) => setCardCollapsed('catalogRules', isCollapsed)}
            title="Catalog extraction"
            actions={
              <button
                className="ghost-button"
                onClick={() => setIsCatalogRulesDialogOpen(true)}
                type="button"
              >
                Edit rules
              </button>
            }
          >
            <p className="panel-copy">
              Map composer hints to catalog abbreviations like BWV, WAB, K.,
              or the default catch-all Op label.
            </p>
            <div className="device-chip">
              <strong>{draftCatalogRules.length} rules configured</strong>
              <span>All rules share the same tag order and parser; only the label and composer hints vary.</span>
            </div>
          </SectionCard>
        </div>
      </div>

      <div className="settings-grid settings-grid--secondary">
        <PlaybackSettingsPanel
          androidAutoTitleScroll={settings.androidAutoTitleScroll ?? true}
          collapsed={collapsedCards.has('playback')}
          collapsible
          currentOutputDevice={currentOutputDevice}
          isAndroid={isAndroid}
          onAndroidAutoTitleScrollChange={onAndroidAutoTitleScrollChange}
          onChange={onPlaybackPreferencesChange}
          onCollapsedChange={(isCollapsed) => setCardCollapsed('playback', isCollapsed)}
          onTonalityAnalysisChange={onTonalityAnalysisChange}
          outputDevices={outputDevices}
          playback={settings.playback}
          tonalityAnalysis={settings.tonalityAnalysis ?? 'simple'}
        />

        <SettingsPanel
          collapsed={collapsedCards.has('appearance')}
          collapsible
          onCollapsedChange={(isCollapsed) => setCardCollapsed('appearance', isCollapsed)}
          onThemeChange={onThemeChange}
          onUiPrefsChange={onUiPrefsChange}
          settings={settings}
          uiPrefs={uiPrefs}
        />
      </div>

      <AiNotesSettingsPanel
        aiNotes={settings.aiNotes}
        collapsed={collapsedCards.has('aiNotes')}
        collapsible
        isAndroid={isAndroid}
        onAiNotesChange={onAiNotesSettingsChange}
        onCollapsedChange={(isCollapsed) => setCardCollapsed('aiNotes', isCollapsed)}
      />

      <CatalogExportSettingsPanel
        catalogExport={settings.catalogExport}
        collapsed={collapsedCards.has('catalogExport')}
        collapsible
        isAndroid={isAndroid}
        onCatalogExportChange={onCatalogExportSettingsChange}
        onCollapsedChange={(isCollapsed) => setCardCollapsed('catalogExport', isCollapsed)}
      />

      <RemoteSettingsPanel
        cacheCollapsed={collapsedCards.has('remoteCache')}
        collapsible
        onCacheCollapsedChange={(isCollapsed) => setCardCollapsed('remoteCache', isCollapsed)}
        onTargetsCollapsedChange={(isCollapsed) => setCardCollapsed('remoteTargets', isCollapsed)}
        targets={remoteTargets}
        targetsCollapsed={collapsedCards.has('remoteTargets')}
        onTargetsChange={onRemoteTargetsChange}
        autoSyncOnStartup={settings.autoSyncOnStartup ?? false}
        onAutoSyncOnStartupChange={onAutoSyncOnStartupChange}
        remoteStorageOnly={remoteStorageOnly ?? settings.remoteStorageOnly ?? false}
        onRemoteStorageOnlyChange={onRemoteStorageOnlyChange}
      />

      <DiagnosticLogsPanel
        collapsed={collapsedCards.has('diagnosticLogs')}
        collapsible
        loggingSettings={settings.logging}
        onCollapsedChange={(isCollapsed) => setCardCollapsed('diagnosticLogs', isCollapsed)}
        onLoggingSettingsChange={onLoggingSettingsChange}
      />

      {isMappingsDialogOpen ? (
        <ConfigDialog
          copy="Choose a file format, then adjust the database fields Aria stores and the tags that populate each field in descending priority."
          eyebrow="Mappings"
          onClose={() => setIsMappingsDialogOpen(false)}
          title="Database field mappings"
        >
          <FieldMappingsPanel
            mappings={draftMappings}
            onAddField={onAddField}
            onRemoveField={onRemoveField}
            onSave={onSaveMappings}
            onSelectFormat={onSelectMappingFormat}
            onUpdateField={onUpdateField}
            selectedFormat={selectedMappingFormat}
            variant="dialog"
          />
        </ConfigDialog>
      ) : null}

      {isCatalogRulesDialogOpen ? (
        <ConfigDialog
          copy="Choose which catalog labels Aria should look for. All labels share the same extraction order; composer hints decide when a label is considered before the catch-all Op rule."
          eyebrow="Catalog Rules"
          onClose={() => setIsCatalogRulesDialogOpen(false)}
          title="Catalog extraction rules"
        >
          <CatalogRulesPanel
            rules={draftCatalogRules}
            onAddRule={onAddCatalogRule}
            onRemoveRule={onRemoveCatalogRule}
            onSave={onSaveCatalogRules}
            onUpdateRule={onUpdateCatalogRule}
            variant="dialog"
          />
        </ConfigDialog>
      ) : null}
    </div>
  );
}

type ConfigDialogProps = {
  children: ReactNode;
  copy: string;
  eyebrow: string;
  onClose: () => void;
  title: string;
};

function ConfigDialog({
  children,
  copy,
  eyebrow,
  onClose,
  title,
}: ConfigDialogProps) {
  return (
    <div className="dialog-backdrop" onClick={onClose} role="presentation">
      <div
        aria-labelledby="settings-config-dialog-title"
        aria-modal="true"
        className="dialog-card dialog-card--wide"
        onClick={(event) => event.stopPropagation()}
        role="dialog"
      >
        <div className="dialog-card__header">
          <div>
            <p className="section-card__eyebrow">{eyebrow}</p>
            <h3 id="settings-config-dialog-title">{title}</h3>
          </div>
          <button className="ghost-button" onClick={onClose} type="button">
            Close
          </button>
        </div>

        <p className="dialog-card__copy">{copy}</p>
        {children}
      </div>
    </div>
  );
}
