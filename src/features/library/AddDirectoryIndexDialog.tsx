import { useEffect } from 'react';
import type { LibraryRootMode, PortableIndexProbe } from '../../types/aria';

type AddDirectoryIndexDialogProps = {
  path: string;
  probe: PortableIndexProbe;
  isSubmitting: boolean;
  onChoose: (mode: LibraryRootMode) => void;
  onCancel: () => void;
};

function formatIndexDate(iso: string | null): string | null {
  if (!iso) {
    return null;
  }
  const parsed = new Date(iso);
  if (Number.isNaN(parsed.getTime())) {
    return iso;
  }
  return parsed.toLocaleString();
}

export function AddDirectoryIndexDialog({
  path,
  probe,
  isSubmitting,
  onChoose,
  onCancel,
}: AddDirectoryIndexDialogProps) {
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !isSubmitting) {
        onCancel();
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [isSubmitting, onCancel]);

  const formattedDate = formatIndexDate(probe.generatedAt);

  return (
    <div
      className="dialog-backdrop"
      onClick={() => {
        if (!isSubmitting) {
          onCancel();
        }
      }}
      role="presentation"
    >
      <div
        aria-labelledby="add-directory-index-dialog-title"
        aria-modal="true"
        className="dialog-card"
        onClick={(event) => event.stopPropagation()}
        role="dialog"
      >
        <div className="dialog-card__header">
          <div>
            <p className="section-card__eyebrow">Portable Library Index</p>
            <h3 id="add-directory-index-dialog-title">Existing Aria index found</h3>
          </div>
          <button
            className="ghost-button"
            disabled={isSubmitting}
            onClick={onCancel}
            type="button"
          >
            Cancel
          </button>
        </div>

        <p className="dialog-card__copy">
          This folder already contains an Aria portable index (<code>_aria_index/{probe.indexFile ?? 'index.json.gz'}</code>).
          Importing the index loads tracks and cached artwork without reading audio files—ideal for
          Google Drive streaming mode, cloud mounts, and network folders.
        </p>

        <div className="device-chip">
          <strong>{path}</strong>
          <span>
            {probe.trackCount.toLocaleString()} track{probe.trackCount === 1 ? '' : 's'}
            {formattedDate ? ` • Updated ${formattedDate}` : ''}
          </span>
        </div>

        <div className="dialog-card__actions">
          <button
            disabled={isSubmitting}
            onClick={() => onChoose('portableIndex')}
            type="button"
          >
            {isSubmitting ? 'Importing...' : 'Import portable index (Recommended)'}
          </button>
          <button
            className="ghost-button"
            disabled={isSubmitting}
            onClick={() => onChoose('localScan')}
            type="button"
          >
            Scan audio files locally
          </button>
        </div>
      </div>
    </div>
  );
}
