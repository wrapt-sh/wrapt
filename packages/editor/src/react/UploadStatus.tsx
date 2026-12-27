import { Button, Icon } from '@wrapt/ui';
import { TriangleAlert, X } from 'lucide-react';
import { useSyncExternalStore } from 'react';
import type { UploadsStore } from './uploads.ts';

/**
 * What the uploads say to people who cannot see the inline "Uploading…" widget (a polite status
 * region), and the failures (an alert each, until dismissed).
 */
export function UploadStatus({ store }: { store: UploadsStore }) {
  const { pending, errors } = useSyncExternalStore(store.subscribe, store.getState);
  return (
    <>
      <div role="status" aria-live="polite" className="wrapt-sr-only">
        {pending.map((p) => `Uploading ${p.name}…`).join(' ')}
      </div>
      {errors.map((error) => (
        <div key={error.id} className="wrapt-alert" role="alert">
          <Icon icon={TriangleAlert} />
          <span className="wrapt-alert__text">{error.message}</span>
          <Button
            variant="ghost"
            size="sm"
            aria-label="Dismiss"
            onClick={() => {
              store.dismiss(error.id);
            }}
          >
            <Icon icon={X} />
          </Button>
        </div>
      ))}
    </>
  );
}
