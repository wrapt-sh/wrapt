import { useEffect, useMemo, useState } from 'react';
import type { LocationAdapter } from '@/boot/location';
import type { PlatformApi } from '@/data/api';
import {
  AuthError,
  exchangeSetup,
  getSetupSession,
  type AuthOptions,
} from '@/shell/onboarding/public/auth-api';
import { tokenParam, useAuthOptions, useRemoveFragment } from '@/shell/onboarding/public/fragment';
import { computerWord } from '../computer';
import { Shell } from '../look/Shell';
import { isLoopbackUrl, isPublicUrl } from '../loopback';
import { screenAfterReload, setupFlow, type FlowContext } from '../plan/flow';
import { peopleFacts } from '../plan/people';
import { blankPlan } from '../plan/plan';
import { SETUP_PATH } from '../state';
import { BringBackCard } from './BringBackCard';
import { BAD_CODE_TEXT } from './entry-api';
import { readProgress } from './progress';
import { RunsOn } from './RunsOn';
import { SetupFlow, type FlowStart } from './SetupFlow';

const UNREACHABLE = 'The server could not be reached. Check your connection.';

export interface SetupEntryPageProps {
  api: PlatformApi;
  location: LocationAdapter;
  /** Removes the token from the address bar. Defaults to `history.replaceState`. */
  replaceUrl?: (url: string) => void;
}

/** How this visitor got in, once that is known. */
interface Entry {
  /** The setup code still has to be typed. */
  code: boolean;
  /** The code of the setup link, when it was good. */
  token: string;
  error: string | null;
}

/** The server could not be reached, or said it is not ready: not the code's fault. */
const isUnreachable = (error: unknown): boolean =>
  error instanceof AuthError && (error.kind === 'network' || error.kind === 'unavailable');

/** What is wrong with a setup code, or with the way to the server. */
const codeProblem = (error: unknown): string =>
  isUnreachable(error) ? UNREACHABLE : BAD_CODE_TEXT;

/** Lets the visitor in: the setup link, this computer, or a live setup session. */
async function enter(api: PlatformApi, token: string, local: boolean, signal: AbortSignal) {
  const entry: Entry = { code: !local, token: '', error: null };
  if (token !== '') {
    try {
      await exchangeSetup(api, token, signal);
      return { ...entry, code: false, token };
    } catch (error) {
      return local ? entry : { ...entry, error: codeProblem(error) };
    }
  }
  if (local) return entry;
  try {
    return { ...entry, code: !(await getSetupSession(api, signal)) };
  } catch {
    return entry;
  }
}

/**
 * `/setup` for a visitor without a session (ADR-0130): the questions, then the list that sets
 * Wrapt up, on this page. Nothing is created before "Set up Wrapt".
 *
 * A setup link's `#token=` is exchanged and removed from the address bar. Otherwise a browser on
 * the computer Wrapt runs on (`options.local`) or one with a live setup session is let in, and any
 * other browser is asked for the setup code first. `?path=new` (the desktop app, which asked the
 * first question itself) starts after Start. A reload goes on with the answers of this tab.
 */
export function SetupEntryPage({ api, location, replaceUrl }: SetupEntryPageProps) {
  const [token] = useState(() => tokenParam(location.hash));
  const [startNew] = useState(() => new URLSearchParams(location.search).get('path') === 'new');
  const [kept] = useState(readProgress);
  const options = useAuthOptions(api);
  useRemoveFragment(location, replaceUrl);
  const [entry, setEntry] = useState<Entry | null>(null);
  const [bringBack, setBringBack] = useState(false);

  const local = options?.local === true;
  const adminExists = options?.admin_exists === true;

  useEffect(() => {
    if (options === undefined || adminExists) return;
    const controller = new AbortController();
    void enter(api, token, local, controller.signal).then((result) => {
      if (!controller.signal.aborted) setEntry(result);
    });
    return () => {
      controller.abort();
    };
  }, [api, token, options, local, adminExists]);

  useEffect(() => {
    // An administrator exists: nobody creates a second one here; sign in and go on with setup.
    if (adminExists) location.replace(`/login?return=${encodeURIComponent(SETUP_PATH)}`);
  }, [adminExists, location]);

  const loopback = isLoopbackUrl(location.href);
  const context = useMemo<FlowContext>(
    () => ({ local, loopback, code: entry?.code ?? false, resumed: null }),
    [local, loopback, entry],
  );

  if (options === undefined || adminExists || entry === null) {
    return (
      <Shell screen="loading" progress={0}>
        <p role="status" className="ob3-note">
          Loading…
        </p>
      </Shell>
    );
  }
  if (bringBack) {
    return (
      <BringBackCard
        api={api}
        location={location}
        onBack={() => {
          setBringBack(false);
        }}
      />
    );
  }

  const here = `this ${computerWord()}`;
  const where = local ? here : 'this server';
  const start = firstScreen(context, entry, kept, startNew || token !== '');
  return (
    <SetupFlow
      api={api}
      context={context}
      start={start}
      here={here}
      where={where}
      runsOn={<RunsOn where={where} host={new URL(location.href).host} />}
      publicAddress={isPublicUrl(location.href)}
      facts={peopleFacts(signInOf(options))}
      provider={options?.providers[0]?.display_name ?? null}
      ownOrigin={new URL(location.href).origin}
      onCode={async (code) => {
        try {
          await exchangeSetup(api, code);
          return null;
        } catch (error) {
          return codeProblem(error);
        }
      }}
      onBringBack={
        local && loopback
          ? () => {
              setBringBack(true);
            }
          : undefined
      }
      go={(to) => {
        location.assign(to);
      }}
      onDone={() => {
        // The new session starts with the page: the first project is asked there.
        location.assign(SETUP_PATH);
      }}
    />
  );
}

/** Where the questions start: Start, after it, or where this tab was before a reload. */
function firstScreen(
  context: FlowContext,
  entry: Entry,
  kept: ReturnType<typeof readProgress>,
  past: boolean,
): FlowStart {
  const base = { code: entry.token, codeError: entry.error };
  // "Just me" needs this computer; the answers may come from a page that had it.
  if (kept !== null && (kept.plan.use !== 'solo' || context.local)) {
    const flow = setupFlow('new', kept.plan, context);
    const screen = screenAfterReload(flow, kept);
    return {
      ...base,
      plan: kept.plan,
      screen,
      path: screen === 'start' ? null : 'new',
      pasted: kept.pasted,
      reloaded: true,
    };
  }
  const plan = blankPlan();
  if (!past) return { ...base, plan, screen: 'start', path: null };
  return { ...base, plan, screen: context.code ? 'code' : 'use', path: 'new' };
}

/** The sign-in facts of a new team Wrapt: its preset lets people in by invite only. */
function signInOf(options: AuthOptions | null) {
  return {
    password: options?.password ?? true,
    providers: (options?.providers ?? []).map((p) => ({ id: p.slug, name: p.display_name })),
    mode: 'invite' as const,
    domains: [],
  };
}
