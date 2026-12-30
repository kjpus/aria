import { SectionCard } from '../../components/SectionCard';
import type {
  OutputDeviceSnapshot,
  PlaybackPreferences,
  TonalityAnalysisMode,
} from '../../types/aria';

type PlaybackSettingsPanelProps = {
  playback: PlaybackPreferences;
  outputDevices: OutputDeviceSnapshot[];
  currentOutputDevice: OutputDeviceSnapshot;
  onChange: (playback: PlaybackPreferences) => void;
  androidAutoTitleScroll?: boolean;
  onAndroidAutoTitleScrollChange?: (enabled: boolean) => void;
  tonalityAnalysis?: TonalityAnalysisMode;
  onTonalityAnalysisChange?: (mode: TonalityAnalysisMode) => void;
  collapsible?: boolean;
  collapsed?: boolean;
  onCollapsedChange?: (collapsed: boolean) => void;
};

export function PlaybackSettingsPanel({
  playback,
  outputDevices,
  currentOutputDevice,
  onChange,
  androidAutoTitleScroll = true,
  onAndroidAutoTitleScrollChange,
  tonalityAnalysis = 'simple',
  onTonalityAnalysisChange,
  collapsible = false,
  collapsed,
  onCollapsedChange,
}: PlaybackSettingsPanelProps) {
  const selectedDevice =
    outputDevices.find((device) => device.id === playback.outputDeviceId) ?? null;
  const effectiveDevice = selectedDevice ?? currentOutputDevice;
  const exclusiveSupported = effectiveDevice.exclusiveCapable;

  return (
    <SectionCard
      collapsed={collapsed}
      collapsible={collapsible}
      eyebrow="Audio"
      onCollapsedChange={onCollapsedChange}
      title="Playback options"
    >
      <div className="field-stack">
        <label className="field-label" htmlFor="output-device-select">
          Output device
        </label>
        <select
          id="output-device-select"
          value={playback.outputDeviceId ?? ''}
          onChange={(event) => {
            const nextOutputDeviceId = event.target.value || null;
            const nextDevice =
              outputDevices.find((device) => device.id === nextOutputDeviceId) ??
              (nextOutputDeviceId
                ? null
                : (outputDevices.find((device) => device.isDefault) ?? currentOutputDevice));

            onChange({
              ...playback,
              outputDeviceId: nextOutputDeviceId,
              exclusiveMode: nextDevice?.exclusiveCapable
                ? playback.exclusiveMode
                : false,
            });
          }}
        >
          <option value="">System default</option>
          {outputDevices.map((device) => (
            <option key={device.id} value={device.id}>
              {device.name}
              {device.isUsb ? ' (USB DAC)' : ''}
              {device.isBluetooth ? ' (Bluetooth HD)' : ''}
              {device.isDefault ? ' (default)' : ''}
            </option>
          ))}
        </select>
      </div>

      <div className="audio-device-summary">
        <div>
          <span>Current output</span>
          <strong>{currentOutputDevice.name}</strong>
        </div>
        <small>{currentOutputDevice.backend}</small>
      </div>

      <p className="dialog-section__note">
        Aria remembers its in-app volume level separately for each output device without changing system volume.
      </p>

      <label className="checkbox-row" htmlFor="exclusive-mode-checkbox">
        <input
          checked={playback.exclusiveMode}
          disabled={!exclusiveSupported}
          id="exclusive-mode-checkbox"
          onChange={(event) =>
            onChange({
              ...playback,
              exclusiveMode: event.target.checked,
            })
          }
          type="checkbox"
        />
        <span>Exclusive mode / bit-accurate path</span>
      </label>

      <p className="dialog-section__note">
        {exclusiveSupported
          ? 'Aria will use a dedicated bit-accurate path for the selected device (WASAPI exclusive on Windows, direct bit-perfect routing for USB DACs, or direct HD audio routing for Bluetooth on Android) and prefer track-native PCM layouts first. If exclusive playback cannot be opened, Aria will not fall back to shared mode while this setting is enabled. The player-strip volume control is software attenuation, so leave it at 100% if you want an unchanged digital stream.'
          : 'Exclusive mode / bit-accurate path is available for supported endpoints that Aria can address directly (such as external USB DACs or Bluetooth HD headsets on Android, or WASAPI devices on Windows).'}
      </p>

      {onTonalityAnalysisChange ? (
        <>
          <div className="field-stack">
            <label className="field-label" htmlFor="tonality-analysis-select">
              Tonality analysis
            </label>
            <select
              id="tonality-analysis-select"
              onChange={(event) =>
                onTonalityAnalysisChange(event.target.value as TonalityAnalysisMode)
              }
              value={tonalityAnalysis}
            >
              <option value="none">None (Off — hide tonality UI)</option>
              <option value="simple">Simple (DSP + metadata priors)</option>
              <option value="neural_tcn">Neural TCN (Compact pure-Rust chroma model)</option>
              <option value="neural_cqt">Neural CQT (ONNX 6-octave harmonic model)</option>
              <option value="detailed">Detailed (Score-aligned + Simple fallback)</option>
            </select>
          </div>
          <p className="dialog-section__note">
            {tonalityAnalysis === 'none'
              ? 'Tonality analysis is turned off and all key/tonality UI elements are hidden.'
              : tonalityAnalysis === 'simple'
                ? 'Tracks local keys and modulations in the background using classical metadata priors (home key, era, and historical pitch anchoring) without touching the real-time audio path.'
                : tonalityAnalysis === 'neural_tcn'
                  ? 'Runs Aria’s embedded ~500 KB pure-Rust dilated TCN over split bass/treble chroma with boundary-aware Viterbi decoding for higher key accuracy and fewer false modulations.'
                  : tonalityAnalysis === 'neural_cqt'
                    ? 'Runs Aria’s embedded ~2.6 MB ONNX 6-octave log-CQT harmonic sequence model via pure-Rust tract-onnx for richer orchestral and chromatic texture analysis.'
                    : 'Aligns playback to human-annotated RomanText scores (local .rntxt sidecars or the When-in-Rome classical corpus, cached locally) for measure-synced keys and Roman-numeral chords. Automatically falls back to Simple when no score matches.'}
          </p>
        </>
      ) : null}

      {onAndroidAutoTitleScrollChange ? (
        <>
          <label className="checkbox-row" htmlFor="android-auto-title-scroll-checkbox">
            <input
              checked={androidAutoTitleScroll}
              id="android-auto-title-scroll-checkbox"
              onChange={(event) => onAndroidAutoTitleScrollChange(event.target.checked)}
              type="checkbox"
            />
            <span>Scroll long track titles in Android Auto</span>
          </label>
          <p className="dialog-section__note">
            Slowly scrolls long text across Row 1 on Android Auto (showing whichever of Movement/Title or Work is longer on Row 1, the shorter one on Row 2, and Composer / Conductor / Soloist / Ensemble on Row 3). Turn off to keep Row 1 static.
          </p>
        </>
      ) : null}
    </SectionCard>
  );
}
