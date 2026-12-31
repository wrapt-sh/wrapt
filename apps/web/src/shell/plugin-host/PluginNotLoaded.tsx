import { Button } from '@wrapt/ui';
import { useRouter } from '@tanstack/react-router';
import { TriangleAlert } from 'lucide-react';
import { useState } from 'react';
import { appLocation, type LocationAdapter } from '@/boot/location';
import { useShellServices } from '../services';
import type { PluginProblem } from './installed';

export interface PluginNotLoadedProps {
  problem: PluginProblem;
  /** Asks for the plugin's files again; `false` when they still do not come. */
  onTryAgain: () => Promise<boolean>;
  /** For whoever can see the reason there and update the plugin. */
  onOpenPlugins?: (() => void) | undefined;
  onGoHome: () => void;
}

/** What the place of a plugin says when its screens are not here. */
export function problemText({ plugin: { name }, kind }: PluginProblem): {
  heading: string;
  line: string;
} {
  switch (kind) {
    case 'older':
      return {
        heading: `${name} needs an update`,
        line: `The installed version of ${name} was made for an older Wrapt.`,
      };
    case 'newer':
      return {
        heading: `${name} needs a newer Wrapt`,
        line: `The installed version of ${name} was made for a newer Wrapt than this one.`,
      };
    case 'unreachable':
      return {
        heading: `${name} did not load`,
        line: 'Its screens could not be reached. Everything else in Wrapt works.',
      };
    case 'broken':
      return {
        heading: `${name} did not load`,
        line: 'Its screens do not work in this Wrapt. Everything else does.',
      };
    case 'added':
      return {
        heading: `${name} is not on this page yet`,
        line: 'It may have been added after you opened the page. Load the page again to see it.',
      };
  }
}

/**
 * The place of an installed plugin whose screens did not load. Markup follows the project states
 * (`mockup` `.prj-state`), like "not available" and "not installed".
 */
export function PluginNotLoaded({
  problem,
  onTryAgain,
  onOpenPlugins,
  onGoHome,
}: PluginNotLoadedProps) {
  const [state, setState] = useState<'idle' | 'trying' | 'failed'>('idle');
  const { heading, line } = problemText(problem);
  const mayHelp = problem.kind !== 'older' && problem.kind !== 'newer';
  return (
    <section className="mx-auto my-[90px] flex max-w-[460px] flex-col items-center gap-2 p-4 text-center">
      <span aria-hidden="true" className="text-fg-3 [&>svg]:size-[30px]">
        <TriangleAlert />
      </span>
      <h2 className="mt-1.5 text-lg font-semibold">{heading}</h2>
      <p className="text-md text-fg-2">
        {line}{' '}
        {problem.kind !== 'added' &&
          (onOpenPlugins ? 'Admin → Plugins says more.' : mayHelp ? '' : 'Ask a workspace admin.')}
      </p>
      <p role="status" className="text-md text-fg-2 empty:hidden">
        {state === 'failed' && `${problem.plugin.name} still cannot be reached.`}
      </p>
      <div className="mt-2.5 flex gap-2">
        {mayHelp && (
          <Button
            variant="primary"
            disabled={state === 'trying'}
            onClick={() => {
              setState('trying');
              void onTryAgain().then((ok) => {
                if (!ok) setState('failed');
              });
            }}
          >
            Try again
          </Button>
        )}
        {onOpenPlugins && <Button onClick={onOpenPlugins}>Open Plugins</Button>}
        <Button onClick={onGoHome}>Go to Home</Button>
      </div>
    </section>
  );
}

/**
 * Asks for the entry file and, when it comes, loads the page again: the menu, the links and the
 * routes of a plugin are made when the page starts, and a browser may remember that an import failed.
 */
export async function tryAgain(
  { entry, kind }: Pick<PluginProblem, 'entry' | 'kind'>,
  location: Pick<LocationAdapter, 'reload'> = appLocation(),
): Promise<boolean> {
  if (kind === 'added') {
    location.reload();
    return true;
  }
  try {
    const answer = await fetch(entry, { cache: 'no-store' });
    if (!answer.ok) return false;
  } catch {
    return false;
  }
  location.reload();
  return true;
}

/** `PluginNotLoaded` wired to the router, for the module gate. */
export function PluginNotLoadedRoute({ problem }: { problem: PluginProblem }) {
  const router = useRouter();
  const { user } = useShellServices();
  return (
    <PluginNotLoaded
      problem={problem}
      onTryAgain={() => tryAgain(problem)}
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
