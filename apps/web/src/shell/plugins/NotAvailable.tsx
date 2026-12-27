import { Button } from '@wrapt/ui';
import { Box } from 'lucide-react';
import { useRouter } from '@tanstack/react-router';

export interface NotAvailableProps {
  /** The module's name, for example `Meetings`; never an id. */
  moduleLabel: string;
  /** "Go to Home"; the shell wires it to the router. */
  onGoHome?: () => void;
}

/**
 * What a module's route shows while its plugin is not enabled (PL2, ADR-0115). The module is
 * already gone from the rail, the palette and the shortcuts; this is where a bookmark or a typed
 * address lands. Markup follows the project states (`mockup` `.prj-state`).
 */
export function NotAvailable({ moduleLabel, onGoHome }: NotAvailableProps) {
  return (
    <section className="mx-auto my-[90px] flex max-w-[460px] flex-col items-center gap-2 p-4 text-center">
      <span aria-hidden="true" className="text-fg-3 [&>svg]:size-[30px]">
        <Box />
      </span>
      <h2 className="mt-1.5 text-lg font-semibold">{moduleLabel} is not available</h2>
      <p className="text-md text-fg-2">
        This module is switched off for the workspace. Its data is kept. Ask a workspace admin to
        turn it back on.
      </p>
      {onGoHome ? (
        <div className="mt-2.5 flex gap-2">
          <Button onClick={onGoHome}>Go to Home</Button>
        </div>
      ) : null}
    </section>
  );
}

/** `NotAvailable` wired to the router, for the module gate. */
export function NotAvailableRoute({ moduleLabel }: { moduleLabel: string }) {
  const router = useRouter();
  return (
    <NotAvailable
      moduleLabel={moduleLabel}
      onGoHome={() => {
        router.history.push('/');
      }}
    />
  );
}
