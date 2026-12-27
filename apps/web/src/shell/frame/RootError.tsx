import { Button } from '@wrapt/ui';
import { useState } from 'react';
import { release } from '@/release';

function newErrorId(): string {
  // crypto.randomUUID exists only in secure contexts; this view must never throw.
  const uuid = (globalThis.crypto as Partial<Crypto> | undefined)?.randomUUID?.();
  return uuid?.slice(0, 8) ?? Math.random().toString(36).slice(2, 10);
}

/** Last-resort error view: shown for errors the frame cannot contain. */
export function RootError() {
  // Generated once per mounted error view (telemetry will attach it to the report).
  const [errorId] = useState(newErrorId);
  return (
    <main className="flex min-h-screen flex-col items-start justify-center gap-3 bg-bg p-6 text-fg">
      <h1 className="text-xl font-semibold">Something broke</h1>
      <p className="text-md text-fg-2">
        Wrapt hit an unexpected problem. Reloading usually fixes it.
      </p>
      <p className="font-mono text-sm text-fg-3">Error id: {errorId}</p>
      <p className="font-mono text-sm text-fg-3">Release: {release}</p>
      <Button
        variant="primary"
        onClick={() => {
          window.location.reload();
        }}
      >
        Reload
      </Button>
    </main>
  );
}
