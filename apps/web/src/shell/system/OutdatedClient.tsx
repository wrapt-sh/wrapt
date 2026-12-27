import { Button } from '@wrapt/ui';
import { useEffect, useRef } from 'react';

export interface OutdatedClientProps {
  onReload: () => void;
}

/**
 * Blocking prompt for `required` (plan D8): this build is older than the server accepts, so the
 * app stops and offers one action. Full screen, the button takes focus.
 */
export function OutdatedClient({ onReload }: OutdatedClientProps) {
  const button = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    button.current?.focus();
  }, []);
  return (
    <div className="fixed inset-0 z-(--z-dialog) grid place-items-center bg-bg p-4">
      <div
        role="alertdialog"
        aria-modal="true"
        aria-labelledby="outdated-title"
        aria-describedby="outdated-body"
        className="flex w-[min(420px,100%)] flex-col gap-3 rounded-md border border-line-2 bg-surface p-5 shadow-md"
      >
        <h2 id="outdated-title" className="text-lg font-semibold tracking-heading text-fg">
          Reload to continue
        </h2>
        <p id="outdated-body" className="text-md text-fg-2">
          This version of Wrapt is out of date and can no longer talk to the server. Reload to get
          the current version.
        </p>
        <Button ref={button} variant="primary" className="self-start" onClick={onReload}>
          Reload
        </Button>
      </div>
    </div>
  );
}
