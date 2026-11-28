import { useEffect, useState, type ReactNode } from 'react';
import { SectionCard } from '../../components/SectionCard';
import type {
  CatalogRule,
  LibraryFieldMapping,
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
import { DiagnosticLogsPanel } from './DiagnosticLogsPanel';
import {
  fieldMappingFormatLabel,
  normalizeFieldMappingFormat,
  type FieldMappingFormat,
} from '../../lib/field-mapping-presets';
import type { UiPreferences } from '../../lib/ui-preferences';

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
  onAddDirectory: () => void;
  onClearLibrary: () => void;
  onRemoveRoot: (path: string) => void;
  onRescanAll: () => void;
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
  onLoggingSettingsChange?: (settings: import('../../types/aria').LoggingSettings) => void;
  onAiNotesSettingsChange?: (settings: import('../../types/aria').AiNotesSettings) => void;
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
  onAddDirectory,
  onClearLibrary,
  onRemoveRoot,
  onRescanAll,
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
  onLoggingSettingsChange,
  onAiNotesSettingsChange,
  isAndroid = false,
}: SettingsPaneProps) {
  const [isMappingsDialogOpen, setIsMappingsDialogOpen] = useState(false);
  const [isCatalogRulesDialogOpen, setIsCatalogRulesDialogOpen] = useState(false);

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
    <div className="pane-stack">
      <div className="settings-grid">
        <LibraryPanel
          library={library}
          onAddDirectory={onAddDirectory}
          onClearLibrary={onClearLibrary}
          onRemoveRoot={onRemoveRoot}
          onRescanAll={onRescanAll}
        />
        <div className="pane-stack">
          <SectionCard
            eyebrow="Mappings"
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
            eyebrow="Catalog Rules"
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
          currentOutputDevice={currentOutputDevice}
          onChange={onPlaybackPreferencesChange}
          outputDevices={outputDevices}
          playback={settings.playback}
        />

        <SettingsPanel
          onThemeChange={onThemeChange}
          onUiPrefsChange={onUiPrefsChange}
          settings={settings}
          uiPrefs={uiPrefs}
        />
      </div>

      <AiNotesSettingsPanel
        aiNotes={settings.aiNotes}
        isAndroid={isAndroid}
        onAiNotesChange={onAiNotesSettingsChange}
      />

      <RemoteSettingsPanel
        targets={remoteTargets}
        onTargetsChange={onRemoteTargetsChange}
        autoSyncOnStartup={settings.autoSyncOnStartup ?? false}
        onAutoSyncOnStartupChange={onAutoSyncOnStartupChange}
        remoteStorageOnly={remoteStorageOnly ?? settings.remoteStorageOnly ?? false}
        onRemoteStorageOnlyChange={onRemoteStorageOnlyChange}
      />

      <DiagnosticLogsPanel
        loggingSettings={settings.logging}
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
