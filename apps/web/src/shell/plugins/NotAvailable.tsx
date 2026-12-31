import { Button } from '@wrapt/ui';
import { Box } from 'lucide-react';
import { useRouter } from '@tanstack/react-router';
import { useShellServices } from '../services';

export interface NotAvailableProps {
  /** The module's name, for example `Meetings`; never an id. */
  moduleLabel: string;
  /** `false`: this Wrapt does not have the plugin at all, and the text says how it gets one. */
  installed?: boolean;
  /** "Open Plugins", for whoever can add one; without it the text names whom to ask. */
  onOpenPlugins?: (() => void) | undefined;
  /** "Go to Home"; the shell wires it to the router. */
  onGoHome?: () => void;
}

/** Why a page or an item of a plugin that is not installed is not here, and what to do. */
export function notInstalledText(pluginName: string, admin: boolean): string {
  return `${pluginName} is a plugin, and this Wrapt does not have it. ${
    admin ? 'You add plugins in Admin → Plugins.' : 'Ask a workspace admin to add it.'
  }`;
}

/**
 * What a module's route shows while its plugin is not enabled (PL2, ADR-0115). The module is
 * already gone from the rail, the palette and the shortcuts; this is where a bookmark or a typed
 * address lands. A page of a plugin that is not installed says that instead. Markup follows the
 * project states (`mockup` `.prj-state`).
 */
export function NotAvailable({
  moduleLabel,
  installed = true,
  onOpenPlugins,
  onGoHome,
}: NotAvailableProps) {
  return (
    <section className="mx-auto my-[90px] flex max-w-[460px] flex-col items-center gap-2 p-4 text-center">
      <span aria-hidden="true" className="text-fg-3 [&>svg]:size-[30px]">
        <Box />
      </span>
      <h2 className="mt-1.5 text-lg font-semibold">
        {moduleLabel} is not {installed ? 'available' : 'installed'}
      </h2>
      <p className="text-md text-fg-2">
        {installed
          ? 'This module is switched off for the workspace. Its data is kept. Ask a workspace admin to turn it back on.'
          : notInstalledText(moduleLabel, onOpenPlugins !== undefined)}
      </p>
      {onOpenPlugins || onGoHome ? (
        <div className="mt-2.5 flex gap-2">
          {onOpenPlugins && (
            <Button variant="primary" onClick={onOpenPlugins}>
              Open Plugins
            </Button>
          )}
          {onGoHome && <Button onClick={onGoHome}>Go to Home</Button>}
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

/** The same for a page or a link of a plugin that is not installed. */
export function NotInstalledRoute({ pluginName }: { pluginName: string }) {
  const router = useRouter();
  const { user } = useShellServices();
  return (
    <NotAvailable
      moduleLabel={pluginName}
      installed={false}
      onOpenPlugins={
        user.role === 'admin'
          ? () => {
              router.history.push('/admin/plugins');
            }
          : undefined
      }
      onGoHome={() => {
        router.history.push('/');
      }}
    />
  );
}
