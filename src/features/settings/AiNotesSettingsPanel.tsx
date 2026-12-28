import { useEffect, useState } from 'react';
import { SectionCard } from '../../components/SectionCard';
import {
  AI_DEPTH_OPTIONS,
  AI_MAX_CUSTOM_PROMPT_CHARS,
  AI_PROMPT_PRESETS,
  getAiDepthOption,
  togglePromptPreset,
} from '../../lib/aiAnalysis';
import {
  clearAiCache,
  getAiCacheStats,
  listAiModels,
  testAiConnection,
  updateAiNotesSettings,
} from '../../lib/aria';
import type {
  AiAnalysisDepth,
  AiCliProvider,
  AiModelOption,
  AiNotesMode,
  AiNotesSettings,
  AiNotesTransport,
  AiNotesTrigger,
} from '../../types/aria';

type AiNotesSettingsPanelProps = {
  aiNotes?: AiNotesSettings;
  isAndroid?: boolean;
  onAiNotesChange?: (aiNotes: AiNotesSettings) => void;
  collapsible?: boolean;
  collapsed?: boolean;
  onCollapsedChange?: (collapsed: boolean) => void;
};

const DEFAULT_AI_NOTES_SETTINGS: AiNotesSettings = {
  mode: 'off',
  trigger: 'on_demand',
  transport: 'api',
  provider: 'gemini',
  model: 'gemini-2.5-flash',
  apiBaseUrl: 'https://generativelanguage.googleapis.com/v1beta',
  cliProvider: 'antigravity',
  cliBinaryPath: '',
  cliModel: '',
  detailLevel: 'concise',
  maxOutputTokens: 500,
  temperature: 0.3,
  disableThinking: true,
  customPrompt: '',
  hasStoredApiKey: false,
  hasEnvApiKey: false,
  envVarName: null,
  cliSupported: true,
  cliAvailable: false,
  cliResolvedPath: null,
};

const DEPTH_DEFAULT_TOKENS = new Set(AI_DEPTH_OPTIONS.map((o) => o.recommendedTokens));

const BUILTIN_MODEL_PRESETS: AiModelOption[] = [
  { id: 'gemini-2.5-flash', displayName: 'Gemini 2.5 Flash (Recommended)' },
  { id: 'gemini-2.5-flash-lite', displayName: 'Gemini 2.5 Flash-Lite' },
  { id: 'gemini-2.5-pro', displayName: 'Gemini 2.5 Pro' },
  { id: 'gemini-3-flash', displayName: 'Gemini 3 Flash' },
];

const BUILTIN_CLI_MODEL_PRESETS: Record<AiCliProvider, AiModelOption[]> = {
  antigravity: [
    { id: 'gemini-4-hydrogen-low', displayName: 'Gemini Hydrogen (Low) — Fast' },
    { id: 'gemini-4-hydrogen-medium', displayName: 'Gemini Hydrogen (Medium)' },
    { id: 'gemini-4-neon-medium', displayName: 'Gemini Neon (Medium)' },
    { id: 'gemini-4-neon-high', displayName: 'Gemini Neon (High)' },
    { id: 'gemini-4-carbon-medium', displayName: 'Gemini Carbon (Medium)' },
  ],
  gemini: [
    { id: 'gemini-2.5-flash', displayName: 'Gemini 2.5 Flash (Recommended)' },
    { id: 'gemini-2.5-pro', displayName: 'Gemini 2.5 Pro' },
    { id: 'gemini-2.5-flash-lite', displayName: 'Gemini 2.5 Flash-Lite' },
    { id: 'gemini-3-flash', displayName: 'Gemini 3 Flash' },
    { id: 'gemini-3-pro', displayName: 'Gemini 3 Pro' },
  ],
};

const CLI_PROVIDER_OPTIONS: Array<{ value: AiCliProvider; label: string; binary: string }> = [
  { value: 'antigravity', label: 'Antigravity CLI (agy)', binary: 'agy' },
  { value: 'gemini', label: 'Gemini CLI (gemini)', binary: 'gemini' },
];

export function AiNotesSettingsPanel({
  aiNotes,
  isAndroid = false,
  onAiNotesChange,
  collapsible = false,
  collapsed,
  onCollapsedChange,
}: AiNotesSettingsPanelProps) {
  const incoming: AiNotesSettings = {
    ...DEFAULT_AI_NOTES_SETTINGS,
    ...(aiNotes ?? {}),
    transport: isAndroid ? 'api' : aiNotes?.transport ?? 'api',
    cliProvider: aiNotes?.cliProvider ?? 'antigravity',
    cliBinaryPath: aiNotes?.cliBinaryPath ?? '',
    cliModel: aiNotes?.cliModel ?? '',
    cliSupported: !isAndroid && (aiNotes?.cliSupported ?? true),
    detailLevel: aiNotes?.detailLevel ?? 'concise',
  };

  const [draft, setDraft] = useState<AiNotesSettings>(incoming);
  const [apiKeyInput, setApiKeyInput] = useState('');
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [fetchedModels, setFetchedModels] = useState<AiModelOption[]>([]);
  const [isLoadingModels, setIsLoadingModels] = useState(false);
  const [isSaving, setIsSaving] = useState(false);
  const [isTesting, setIsTesting] = useState(false);
  const [isClearingCache, setIsClearingCache] = useState(false);
  const [cacheCount, setCacheCount] = useState<number | null>(null);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);

  useEffect(() => {
    setDraft({
      ...DEFAULT_AI_NOTES_SETTINGS,
      ...(aiNotes ?? {}),
      transport: isAndroid ? 'api' : aiNotes?.transport ?? 'api',
      cliProvider: aiNotes?.cliProvider ?? 'antigravity',
      cliBinaryPath: aiNotes?.cliBinaryPath ?? '',
      cliModel: aiNotes?.cliModel ?? '',
      cliSupported: !isAndroid && (aiNotes?.cliSupported ?? true),
      detailLevel: aiNotes?.detailLevel ?? 'concise',
    });
  }, [aiNotes, isAndroid]);

  useEffect(() => {
    getAiCacheStats()
      .then((stats) => setCacheCount(stats.entryCount))
      .catch(() => setCacheCount(null));
  }, []);

  const canUseCli = !isAndroid && draft.cliSupported;
  const isCliMode = canUseCli && draft.transport === 'cli';
  const activeCliMeta =
    CLI_PROVIDER_OPTIONS.find((opt) => opt.value === draft.cliProvider) ?? CLI_PROVIDER_OPTIONS[0];
  const modelOptions =
    fetchedModels.length > 0
      ? fetchedModels
      : isCliMode
        ? BUILTIN_CLI_MODEL_PRESETS[draft.cliProvider]
        : BUILTIN_MODEL_PRESETS;
  const hasUnsavedChanges =
    apiKeyInput.trim().length > 0 ||
    draft.mode !== incoming.mode ||
    draft.trigger !== incoming.trigger ||
    draft.transport !== incoming.transport ||
    draft.cliProvider !== incoming.cliProvider ||
    draft.cliBinaryPath !== incoming.cliBinaryPath ||
    draft.cliModel !== incoming.cliModel ||
    draft.model !== incoming.model ||
    draft.apiBaseUrl !== incoming.apiBaseUrl ||
    draft.detailLevel !== incoming.detailLevel ||
    draft.maxOutputTokens !== incoming.maxOutputTokens ||
    draft.temperature !== incoming.temperature ||
    draft.disableThinking !== incoming.disableThinking ||
    draft.customPrompt !== incoming.customPrompt;

  const savedModeLabel =
    incoming.mode === 'prefer_ai'
      ? 'Prefer AI'
      : incoming.mode === 'fallback'
        ? 'Fallback'
        : 'Off';
  const savedTriggerLabel = incoming.trigger === 'auto' ? 'Automatic (3s)' : 'By request';
  const savedDepthLabel = getAiDepthOption(incoming.detailLevel).shortLabel;
  const activeDepthOption = getAiDepthOption(draft.detailLevel);
  const savedModelLabel =
    incoming.transport === 'cli'
      ? incoming.cliModel.trim() || `${activeCliMeta.label} default`
      : incoming.model;

  const statusChipTitle = isCliMode
    ? `${activeCliMeta.label} (Desktop, Project-Free)`
    : isAndroid
      ? 'API Key (Encrypted with Android Keystore)'
      : 'API Key Source (Environment First, Then Encrypted Local Storage)';

  const keyStatusText = isCliMode
    ? draft.cliAvailable
      ? `Detected: ${draft.cliResolvedPath ?? activeCliMeta.binary} • Saved config: ${savedModeLabel} / ${savedTriggerLabel} / ${savedDepthLabel} / ${savedModelLabel}`
      : `${activeCliMeta.label} not found in PATH or default install folders (install it or set a custom path in Advanced CLI Path) • Saved config: ${savedModeLabel}`
    : draft.hasEnvApiKey
      ? `Active key: ${draft.envVarName ?? 'GEMINI_API_KEY'} (environment) • Saved config: ${savedModeLabel} / ${savedTriggerLabel} / ${savedDepthLabel} / ${incoming.model}`
      : draft.hasStoredApiKey
        ? `Active key: ${isAndroid ? 'Encrypted with Android Keystore' : 'Encrypted in local storage'} • Saved config: ${savedModeLabel} / ${savedTriggerLabel} / ${savedDepthLabel} / ${incoming.model}`
        : isAndroid
          ? `No API key saved yet. Enter your Gemini API key below (encrypted on device with Android Keystore) • Saved config: ${savedModeLabel}`
          : `No API key detected (set ARIA_GEMINI_API_KEY or GEMINI_API_KEY, or save an encrypted key below) • Saved config: ${savedModeLabel}`;

  async function persistSettings(
    nextSettings: AiNotesSettings,
    options: { apiKey?: string | null; clearApiKey?: boolean; successText?: string } = {},
  ) {
    setIsSaving(true);
    setErrorMessage(null);
    setStatusMessage(null);
    try {
      const updatedSnapshot = await updateAiNotesSettings({
        settings: nextSettings,
        apiKey: options.clearApiKey ? null : options.apiKey ?? null,
        clearApiKey: Boolean(options.clearApiKey),
      });
      const saved = updatedSnapshot.aiNotes ?? nextSettings;
      setDraft(saved);
      onAiNotesChange?.(saved);
      if (options.apiKey || options.clearApiKey) {
        setApiKeyInput('');
      }
      setStatusMessage(
        options.successText ??
          (options.clearApiKey
            ? 'Saved API key cleared.'
            : 'AI composition notes settings saved.'),
      );
    } catch (err) {
      setErrorMessage(String(err));
    } finally {
      setIsSaving(false);
    }
  }

  async function handleSave(clearApiKey = false) {
    if (collapsed) {
      onCollapsedChange?.(false);
    }
    await persistSettings(draft, {
      apiKey: clearApiKey ? null : apiKeyInput.trim() || null,
      clearApiKey,
    });
  }

  async function handleFetchModels() {
    setIsLoadingModels(true);
    setErrorMessage(null);
    setStatusMessage(null);
    try {
      const models = await listAiModels(draft, isCliMode ? null : apiKeyInput.trim() || null);
      setFetchedModels(models);
      setStatusMessage(
        isCliMode
          ? `Loaded ${models.length} models from ${activeCliMeta.label}.`
          : `Loaded ${models.length} text-generation models from Gemini API.`,
      );
    } catch (err) {
      setErrorMessage(String(err));
    } finally {
      setIsLoadingModels(false);
    }
  }

  async function handleTestConnection() {
    if (collapsed) {
      onCollapsedChange?.(false);
    }
    setIsTesting(true);
    setErrorMessage(null);
    setStatusMessage(null);
    try {
      const reply = await testAiConnection(draft, isCliMode ? null : apiKeyInput.trim() || null);
      setStatusMessage(reply);
    } catch (err) {
      setErrorMessage(String(err));
    } finally {
      setIsTesting(false);
    }
  }

  async function handleClearCache() {
    setIsClearingCache(true);
    setErrorMessage(null);
    setStatusMessage(null);
    try {
      const stats = await clearAiCache();
      setCacheCount(stats.entryCount);
      setStatusMessage('Cleared cached AI composition notes.');
    } catch (err) {
      setErrorMessage(String(err));
    } finally {
      setIsClearingCache(false);
    }
  }

  return (
    <SectionCard
      collapsed={collapsed}
      collapsible={collapsible}
      eyebrow="Notes & Context"
      onCollapsedChange={onCollapsedChange}
      title="AI Composition Notes (Optional)"
      actions={
        <div className="inline-actions">
          <button
            className="ghost-button"
            disabled={isTesting}
            onClick={() => void handleTestConnection()}
            type="button"
          >
            {isTesting ? 'Testing…' : 'Test Connection'}
          </button>
          <button
            disabled={isSaving}
            onClick={() => void handleSave(false)}
            type="button"
          >
            {isSaving ? 'Saving…' : hasUnsavedChanges ? 'Save AI Settings *' : 'Save AI Settings'}
          </button>
        </div>
      }
    >
      <p className="panel-copy">
        Configure AI for composition program notes and the Playlists AI Assistant (library queries
        &amp; playlist generation) using either a Google Gemini API key or (on desktop) a local AI
        CLI (Antigravity CLI or Gemini CLI) running without a project. Artist and composer
        biographies remain powered by Wikipedia and MusicBrainz.
      </p>

      <div className="device-chip">
        <strong>{statusChipTitle}</strong>
        <span>{keyStatusText}</span>
      </div>

      {statusMessage ? <p className="ai-settings__status">{statusMessage}</p> : null}
      {errorMessage ? <p className="ai-settings__error">{errorMessage}</p> : null}

      <div className="ai-settings__grid">
        <div className="field-stack">
          <label className="field-label" htmlFor="ai-notes-mode">
            Composition AI Mode
          </label>
          <select
            id="ai-notes-mode"
            onChange={(event) => {
              const next = {
                ...draft,
                mode: event.target.value as AiNotesMode,
              };
              setDraft(next);
              void persistSettings(next, {
                apiKey: apiKeyInput.trim() || null,
                successText: 'AI mode updated.',
              });
            }}
            value={draft.mode}
          >
            <option value="off">Off (Wikipedia &amp; MusicBrainz only)</option>
            <option value="fallback">Fallback when Wikipedia/MusicBrainz has no match</option>
            <option value="prefer_ai">Prefer AI for compositions (with Wiki toggle)</option>
          </select>
        </div>

        <div className="field-stack">
          <label className="field-label" htmlFor="ai-notes-trigger">
            Triggering
          </label>
          <select
            id="ai-notes-trigger"
            onChange={(event) => {
              const next = {
                ...draft,
                trigger: event.target.value as AiNotesTrigger,
              };
              setDraft(next);
              void persistSettings(next, {
                apiKey: apiKeyInput.trim() || null,
                successText: 'AI triggering updated.',
              });
            }}
            value={draft.trigger}
          >
            <option value="on_demand">By request (click Generate AI Notes)</option>
            <option value="auto">Automatic (after 3s on track; cached works load instantly)</option>
          </select>
        </div>

        {canUseCli ? (
          <div className="field-stack">
            <label className="field-label" htmlFor="ai-notes-transport">
              Connection Method (Desktop)
            </label>
            <select
              id="ai-notes-transport"
              onChange={(event) => {
                const nextTransport = event.target.value as AiNotesTransport;
                const next = {
                  ...draft,
                  transport: nextTransport,
                };
                setDraft(next);
                setFetchedModels([]);
                setShowAdvanced(false);
                void persistSettings(next, {
                  apiKey: nextTransport === 'api' ? apiKeyInput.trim() || null : null,
                  successText:
                    nextTransport === 'cli'
                      ? `Switched AI connection to ${activeCliMeta.label} (project-free).`
                      : 'Switched AI connection to Gemini API Key (HTTP).',
                });
              }}
              value={draft.transport}
            >
              <option value="api">API Key (Gemini HTTP API)</option>
              <option value="cli">Local CLI (No API key required)</option>
            </select>
          </div>
        ) : null}

        {isCliMode ? (
          <>
            <div className="field-stack">
              <label className="field-label" htmlFor="ai-notes-cli-provider">
                CLI Tool
              </label>
              <select
                id="ai-notes-cli-provider"
                onChange={(event) => {
                  const nextProvider = event.target.value as AiCliProvider;
                  const next = {
                    ...draft,
                    cliProvider: nextProvider,
                  };
                  setDraft(next);
                  setFetchedModels([]);
                  void persistSettings(next, {
                    successText: 'CLI provider updated.',
                  });
                }}
                value={draft.cliProvider}
              >
                {CLI_PROVIDER_OPTIONS.map((option) => (
                  <option key={option.value} value={option.value}>
                    {option.label}
                  </option>
                ))}
              </select>
              <span className="ai-settings__hint">
                Runs headlessly in an isolated temporary directory without attaching or creating a
                project.
              </span>
            </div>

            <div className="field-stack">
              <label className="field-label" htmlFor="ai-notes-cli-model">
                CLI Model Override (optional — leave blank for CLI default)
              </label>
              <div className="ai-settings__model-row">
                <input
                  id="ai-notes-cli-model"
                  list="aria-cli-model-presets"
                  onChange={(event) =>
                    setDraft((prev) => ({ ...prev, cliModel: event.target.value }))
                  }
                  placeholder="Blank = CLI default (e.g. gemini-4-hydrogen-low)"
                  type="text"
                  value={draft.cliModel}
                />
                <datalist id="aria-cli-model-presets">
                  {modelOptions.map((option) => (
                    <option key={option.id} value={option.id}>
                      {option.displayName}
                    </option>
                  ))}
                </datalist>
                <button
                  className="ghost-button"
                  disabled={isLoadingModels}
                  onClick={() => void handleFetchModels()}
                  type="button"
                >
                  {isLoadingModels ? 'Loading…' : 'Fetch Models'}
                </button>
              </div>
              <select
                aria-label="Choose a CLI model preset"
                onChange={(event) => {
                  const nextModel = event.target.value === '__default__' ? '' : event.target.value;
                  const next = { ...draft, cliModel: nextModel };
                  setDraft(next);
                  void persistSettings(next, {
                    successText: nextModel
                      ? `CLI model set to ${nextModel}.`
                      : 'CLI model set to CLI default.',
                  });
                }}
                value={
                  draft.cliModel.trim() === ''
                    ? '__default__'
                    : modelOptions.some((m) => m.id === draft.cliModel)
                      ? draft.cliModel
                      : ''
                }
              >
                <option value="__default__">Use CLI default model</option>
                {modelOptions.map((option) => (
                  <option key={option.id} value={option.id}>
                    {option.displayName} ({option.id})
                  </option>
                ))}
              </select>
            </div>
          </>
        ) : (
          <>
            <div className="field-stack">
              <label className="field-label" htmlFor="ai-notes-model">
                Gemini Model ID (editable for newer models)
              </label>
              <div className="ai-settings__model-row">
                <input
                  id="ai-notes-model"
                  list="aria-gemini-model-presets"
                  onChange={(event) =>
                    setDraft((prev) => ({ ...prev, model: event.target.value }))
                  }
                  placeholder="e.g. gemini-2.5-flash or gemini-3-flash"
                  type="text"
                  value={draft.model}
                />
                <datalist id="aria-gemini-model-presets">
                  {modelOptions.map((option) => (
                    <option key={option.id} value={option.id}>
                      {option.displayName}
                    </option>
                  ))}
                </datalist>
                <button
                  className="ghost-button"
                  disabled={isLoadingModels}
                  onClick={() => void handleFetchModels()}
                  type="button"
                >
                  {isLoadingModels ? 'Loading…' : 'Fetch Models'}
                </button>
              </div>
              <select
                aria-label="Choose a model preset"
                onChange={(event) => {
                  if (event.target.value) {
                    const next = { ...draft, model: event.target.value };
                    setDraft(next);
                    void persistSettings(next, {
                      apiKey: apiKeyInput.trim() || null,
                      successText: `Model set to ${event.target.value}.`,
                    });
                  }
                }}
                value={modelOptions.some((m) => m.id === draft.model) ? draft.model : ''}
              >
                <option value="">Quick-pick a model (or type any ID above)…</option>
                {modelOptions.map((option) => (
                  <option key={option.id} value={option.id}>
                    {option.displayName} ({option.id})
                  </option>
                ))}
              </select>
            </div>

            <div className="field-stack">
              <label className="field-label" htmlFor="ai-notes-api-key">
                {isAndroid
                  ? 'Gemini API Key (encrypted with Android Keystore)'
                  : 'Fallback API Key (encrypted locally if env var is unset)'}
              </label>
              <div className="ai-settings__model-row">
                <input
                  autoComplete="off"
                  id="ai-notes-api-key"
                  onChange={(event) => setApiKeyInput(event.target.value)}
                  placeholder={
                    draft.hasStoredApiKey
                      ? 'Encrypted key saved — leave blank to keep'
                      : isAndroid
                        ? 'Paste Gemini API key'
                        : 'Paste Gemini API key (optional if env var is set)'
                  }
                  type="password"
                  value={apiKeyInput}
                />
                {draft.hasStoredApiKey ? (
                  <button
                    className="ghost-button"
                    disabled={isSaving}
                    onClick={() => void handleSave(true)}
                    type="button"
                  >
                    Clear Key
                  </button>
                ) : null}
              </div>
            </div>
          </>
        )}

        <div className="field-stack">
          <label className="field-label" htmlFor="ai-notes-depth">
            Default Analysis Depth
          </label>
          <select
            id="ai-notes-depth"
            onChange={(event) => {
              const nextDepth = event.target.value as AiAnalysisDepth;
              const nextRecommended = getAiDepthOption(nextDepth).recommendedTokens;
              const nextTokens =
                DEPTH_DEFAULT_TOKENS.has(draft.maxOutputTokens) ||
                draft.maxOutputTokens < nextRecommended
                  ? nextRecommended
                  : draft.maxOutputTokens;
              const next = {
                ...draft,
                detailLevel: nextDepth,
                maxOutputTokens: nextTokens,
              };
              setDraft(next);
              void persistSettings(next, {
                apiKey: isCliMode ? null : apiKeyInput.trim() || null,
                successText: `Default analysis depth set to ${getAiDepthOption(nextDepth).shortLabel}.`,
              });
            }}
            value={draft.detailLevel}
          >
            {AI_DEPTH_OPTIONS.map((option) => (
              <option key={option.value} value={option.value}>
                {option.label}
              </option>
            ))}
          </select>
          <span className="ai-settings__hint">
            {activeDepthOption.description} You can also override depth or prompt per composition in
            Now Playing.
          </span>
        </div>

        {!isCliMode ? (
          <>
            <div className="field-stack">
              <label className="field-label" htmlFor="ai-notes-max-tokens">
                Max Output Tokens ({draft.maxOutputTokens})
              </label>
              <input
                id="ai-notes-max-tokens"
                max={8192}
                min={200}
                onChange={(event) => {
                  const parsed = parseInt(event.target.value, 10);
                  setDraft((prev) => ({
                    ...prev,
                    maxOutputTokens: Number.isFinite(parsed) ? parsed : 500,
                  }));
                }}
                step={50}
                type="number"
                value={draft.maxOutputTokens}
              />
              <span className="ai-settings__hint">
                Recommended: 500 (Concise), 1800 (Detailed), 3600 (In-Depth). Deeper per-work
                requests automatically scale above 500 when needed.
              </span>
            </div>

            <div className="field-stack">
              <label className="field-label" htmlFor="ai-notes-temperature">
                Temperature ({draft.temperature.toFixed(1)})
              </label>
              <input
                id="ai-notes-temperature"
                max={1}
                min={0}
                onChange={(event) => {
                  const parsed = parseFloat(event.target.value);
                  setDraft((prev) => ({
                    ...prev,
                    temperature: Number.isFinite(parsed) ? parsed : 0.3,
                  }));
                }}
                step={0.1}
                type="number"
                value={draft.temperature}
              />
              <label className="checkbox-row">
                <input
                  checked={draft.disableThinking}
                  onChange={(event) =>
                    setDraft((prev) => ({
                      ...prev,
                      disableThinking: event.target.checked,
                    }))
                  }
                  type="checkbox"
                />
                <span>Minimize or disable thinking tokens for faster, lower-cost responses</span>
              </label>
            </div>
          </>
        ) : null}
      </div>

      <div className="ai-settings__prompt-block">
        <div className="ai-settings__prompt-header">
          <label className="field-label" htmlFor="ai-notes-custom-prompt">
            Default Analysis Prompt / Focus Guidance (optional)
          </label>
          <div className="ai-settings__prompt-meta">
            <span className="ai-settings__hint">
              {draft.customPrompt.length} / {AI_MAX_CUSTOM_PROMPT_CHARS}
            </span>
            {draft.customPrompt.trim().length > 0 ? (
              <button
                className="ghost-button ai-settings__clear-prompt"
                onClick={() => setDraft((prev) => ({ ...prev, customPrompt: '' }))}
                type="button"
              >
                Clear
              </button>
            ) : null}
          </div>
        </div>
        <div className="ai-prompt-chips" role="group" aria-label="Quick focus presets">
          {AI_PROMPT_PRESETS.map((preset) => {
            const isActive = draft.customPrompt.includes(preset.guidance);
            return (
              <button
                aria-pressed={isActive}
                className={`ai-prompt-chip${isActive ? ' ai-prompt-chip--active' : ''}`}
                key={preset.id}
                onClick={() =>
                  setDraft((prev) => ({
                    ...prev,
                    customPrompt: togglePromptPreset(prev.customPrompt, preset.guidance),
                  }))
                }
                title={preset.guidance}
                type="button"
              >
                {preset.label}
              </button>
            );
          })}
        </div>
        <textarea
          id="ai-notes-custom-prompt"
          maxLength={AI_MAX_CUSTOM_PROMPT_CHARS}
          onChange={(event) =>
            setDraft((prev) => ({ ...prev, customPrompt: event.target.value }))
          }
          placeholder="Optional: guide what Gemini emphasizes (e.g. harmonic modulations, movement structure, orchestration, historical editions, or comparison with related works). Leave blank for Aria's default balanced program notes."
          rows={3}
          value={draft.customPrompt}
        />
      </div>

      <div className="ai-settings__footer-row">
        <button
          className="ghost-button"
          onClick={() => setShowAdvanced((open) => !open)}
          type="button"
        >
          {showAdvanced
            ? 'Hide Advanced'
            : isCliMode
              ? 'Advanced CLI Path'
              : 'Advanced Endpoint'}
        </button>

        <div className="inline-actions">
          <span className="ai-settings__hint">
            Cached AI works: {cacheCount !== null ? cacheCount : '—'}
          </span>
          <button
            className="ghost-button"
            disabled={isClearingCache || cacheCount === 0}
            onClick={() => void handleClearCache()}
            type="button"
          >
            {isClearingCache ? 'Clearing…' : 'Clear AI Cache'}
          </button>
        </div>
      </div>

      {showAdvanced ? (
        <div className="ai-settings__advanced">
          {isCliMode ? (
            <div className="field-stack">
              <label className="field-label" htmlFor="ai-notes-cli-path">
                Custom {activeCliMeta.label} Executable Path (optional)
              </label>
              <input
                id="ai-notes-cli-path"
                onChange={(event) =>
                  setDraft((prev) => ({ ...prev, cliBinaryPath: event.target.value }))
                }
                placeholder={`Leave blank to auto-detect ${activeCliMeta.binary} from PATH or default install folders`}
                type="text"
                value={draft.cliBinaryPath}
              />
            </div>
          ) : (
            <div className="field-stack">
              <label className="field-label" htmlFor="ai-notes-base-url">
                Gemini API Base URL
              </label>
              <input
                id="ai-notes-base-url"
                onChange={(event) =>
                  setDraft((prev) => ({ ...prev, apiBaseUrl: event.target.value }))
                }
                placeholder="https://generativelanguage.googleapis.com/v1beta"
                type="text"
                value={draft.apiBaseUrl}
              />
            </div>
          )}
        </div>
      ) : null}
    </SectionCard>
  );
}
