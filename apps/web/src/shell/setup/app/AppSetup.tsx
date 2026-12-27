import { useCallback, useEffect, useMemo, useState } from 'react';
import { Head, Line } from '../look/parts';
import { Nav, Shell } from '../look/Shell';
import type { AiCard } from '../plan/credentials';
import { canChooseSolo, nextScreen, setupFlow, type FlowContext } from '../plan/flow';
import { acknowledgeFolders, blankPlan, withUse, type SetupSecrets } from '../plan/plan';
import { AiScreen, type AppTool } from '../plan/screens/AiScreen';
import { ElsewhereScreen } from '../plan/screens/ElsewhereScreen';
import { JoinScreen } from '../plan/screens/JoinScreen';
import { PluginsScreen } from '../plan/screens/PluginsScreen';
import { StartScreen, type StartPath } from '../plan/screens/StartScreen';
import { UseScreen } from '../plan/screens/UseScreen';
import { useFlow } from '../plan/use-flow';
import { AppSettingUp } from './AppSettingUp';
import {
  reasonOf,
  type AppHost,
  type ConnectResult,
  type FoundTool,
  type PastedKey,
  type StartOptions,
} from './host';
import { useServer } from './server';
import { ServerPage } from './ServerPage';

const CARDS: readonly AiCard[] = ['claude', 'codex', 'opencode'];

/** `apps/desktop/src-tauri/src/pages.rs` writes these queries. */
export function AppSetup({ host, search }: { host: AppHost; search: string }) {
  useOutsideLinks(host);
  const params = new URLSearchParams(search);
  const at = params.get('at');
  return at === 'starting' || at === 'failed' ? (
    <ServerPage host={host} failed={at === 'failed'} />
  ) : (
    <Questions host={host} join={at === 'join'} address={params.get('origin')} />
  );
}

/** A link to a provider's page opens in the system browser: the app's own page never leaves. */
function useOutsideLinks(host: AppHost) {
  useEffect(() => {
    const onClick = (event: MouseEvent) => {
      const link = event.target instanceof Element ? event.target.closest('a[target]') : null;
      if (!(link instanceof HTMLAnchorElement)) return;
      event.preventDefault();
      void host.openLink(link.href).catch(() => undefined);
    };
    document.addEventListener('click', onClick);
    return () => {
      document.removeEventListener('click', onClick);
    };
  }, [host]);
}

interface QuestionsProps {
  host: AppHost;
  /** The app opened Join, for a link to a Wrapt it does not know (`address`). */
  join: boolean;
  address: string | null;
}

/** Asks the app what this computer can do, then the questions. */
function Questions({ host, join, address }: QuestionsProps) {
  const [options, setOptions] = useState<StartOptions | null>(null);
  const [running, setRunning] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let left = false;
    Promise.all([host.startOptions(), host.state()]).then(
      ([found, state]) => {
        if (left) return;
        // The window was closed during a setup and opened again: its list goes on.
        setRunning(state.setup !== null);
        setOptions(found);
      },
      (error: unknown) => {
        if (!left) setProblem(reasonOf(error));
      },
    );
    return () => {
      left = true;
    };
  }, [host, attempt]);
  if (options !== null) {
    return <Asked host={host} options={options} running={running} join={join} address={address} />;
  }
  return (
    <Shell screen="loading" progress={0}>
      {problem === null ? null : (
        <>
          <Head mark="warn" title="Wrapt could not be opened" />
          <Line tone="bad">{problem}</Line>
          <Nav
            next="Try again"
            onNext={() => {
              setProblem(null);
              setAttempt((now) => now + 1);
            }}
          />
        </>
      )}
    </Shell>
  );
}

/** Why "Just me, on this computer" is off in this app. */
const SOLO_OFF = {
  windows_off: { badge: 'Not on Windows yet', line: 'On Windows, Wrapt runs on a server for now' },
  unavailable: { badge: 'Not in this build', line: 'This build has no server to run' },
} as const;

const withAnswer = (tool: FoundTool, answer: ConnectResult): FoundTool => {
  switch (answer.result) {
    case 'cancelled':
      return tool;
    case 'connected':
      return {
        ...tool,
        connected: true,
        imported: answer.imported,
        notImported: answer.notImported,
        failure: null,
      };
    case 'failed':
      return {
        ...tool,
        // A tool with no key any more takes back the keys it gave before.
        connected: tool.connected && answer.code !== 'no_api_key',
        notImported: answer.notImported,
        failure: { code: answer.code, message: answer.message, detail: answer.detail },
      };
  }
};

const cardOf = (tool: FoundTool, connecting: AiCard | null): AppTool => ({
  card: tool.id as AiCard,
  found: tool.found,
  version: tool.version,
  localModels: tool.localModels,
  state:
    connecting === tool.id
      ? 'connecting'
      : tool.failure !== null
        ? 'failed'
        : tool.connected
          ? 'connected'
          : 'idle',
  imported: tool.imported,
  notImported: tool.notImported,
  problem:
    tool.failure === null
      ? null
      : {
          message: tool.failure.message,
          detail: tool.failure.detail,
          noKey: tool.failure.code === 'no_api_key',
        },
});

/**
 * The browser's questions in the desktop app, before any Wrapt runs on this computer (ADR-0130
 * section 3). "Set up Wrapt" hands the answers to the app, which starts the server; the new
 * Wrapt's own page applies them, and Continue opens it at its first project.
 */
function Asked({
  host,
  options,
  running,
  join,
  address,
}: QuestionsProps & { options: StartOptions; running: boolean }) {
  const here = options.word;
  const exists = options.local_card === 'open';
  const [path, setPath] = useState<StartPath | null>(join ? 'join' : running ? 'new' : null);
  const [plan, setPlan] = useState(() =>
    running ? acknowledgeFolders(withUse(blankPlan(), 'solo')) : blankPlan(),
  );
  const [tools, setTools] = useState<readonly FoundTool[] | null>(null);
  const [lookFailed, setLookFailed] = useState<string | null>(null);
  const [connecting, setConnecting] = useState<AiCard | null>(null);
  const [credentials, setCredentials] = useState<SetupSecrets['credentials']>({});
  const [joinText, setJoinText] = useState(address ?? '');
  const [invited, setInvited] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);

  const context = useMemo<FlowContext>(
    () => ({
      local: options.local_card === 'set_up',
      loopback: true,
      code: false,
      resumed: null,
      app: true,
    }),
    [options],
  );
  const flow = useMemo(() => setupFlow(path ?? 'new', plan, context), [path, plan, context]);
  const { screen, open, next, nav, progress } = useFlow(
    flow,
    { screen: join ? 'join' : running ? 'setup' : 'start' },
    (id) => id !== 'use' || plan.use !== null,
  );
  const [server, refresh] = useServer(host, screen === 'setup');

  // Asked for at once, so that the AI screen has its answer when the person gets there.
  const look = useCallback(() => {
    host.tools().then(
      (found) => {
        setTools(found.tools);
      },
      (error: unknown) => {
        setLookFailed(reasonOf(error));
      },
    );
  }, [host]);
  useEffect(look, [look]);

  const clear = () => {
    setProblem(null);
  };
  /** Runs one request of the open screen; what it refuses stands on that screen. */
  const attempt = (work: () => Promise<void>) => {
    setBusy(true);
    clear();
    work()
      .catch((error: unknown) => {
        setProblem(reasonOf(error));
      })
      .finally(() => {
        setBusy(false);
      });
  };
  const connect = (card: AiCard) => {
    setConnecting(card);
    clear();
    host
      .connect(card)
      .then(
        (answer) => {
          setTools(
            (now) =>
              now?.map((tool) => (tool.id === card ? withAnswer(tool, answer) : tool)) ?? now,
          );
        },
        (error: unknown) => {
          setProblem(reasonOf(error));
        },
      )
      .finally(() => {
        setConnecting(null);
      });
  };
  const begin = () => {
    clear();
    const connected = new Set(tools?.filter((tool) => tool.connected).map((tool) => tool.id));
    const keys: PastedKey[] = connected.has('opencode')
      ? []
      : (['opencode-anthropic', 'opencode-openai'] as const).flatMap((account) => {
          const secret = credentials[account];
          return secret === undefined ? [] : [{ account, secret }];
        });
    open('setup');
    host.begin(plan.plugins, keys).then(
      () => {
        setCredentials({});
      },
      (error: unknown) => {
        // Nothing started: the answers are still here.
        setProblem(reasonOf(error));
        open('ai');
      },
    );
    refresh();
  };

  const content = () => {
    switch (screen) {
      case 'start':
        return (
          <StartScreen
            {...nav}
            dots={exists ? undefined : nav.dots}
            path={path}
            onPath={(to) => {
              clear();
              setPath(to);
            }}
            open={exists ? { here } : undefined}
            link={
              options.runner_shown
                ? {
                    label: options.runner_exists ? `Runner on ${here}` : `Use ${here} as a runner`,
                    onSkip: host.runnerPage,
                  }
                : undefined
            }
            problem={problem}
            onNext={() => {
              if (path === 'join') open('join');
              else if (exists) attempt(() => host.openLocal(options.local_id));
              else open(nextScreen(flow, 'start') ?? 'use');
            }}
          />
        );
      case 'join':
        return invited === null ? (
          <JoinScreen
            {...nav}
            value={joinText}
            onChange={(value) => {
              setJoinText(value);
              clear();
            }}
            error={problem}
            busy={busy}
            line={
              address === null
                ? `Nothing is installed on ${here}.`
                : 'A link pointed to a Wrapt that is not in your list. Nothing was loaded.'
            }
            onNext={() => {
              attempt(async () => {
                const joined = await host.join(joinText);
                if (joined.kind === 'invite') setInvited(joined.id);
                else if (joined.shown) host.listPage();
              });
            }}
          />
        ) : (
          <>
            <Head title="Accept the invite in your browser">Then sign in here.</Head>
            {problem === null ? null : <Line tone="bad">{problem}</Line>}
            <Nav
              onBack={() => {
                clear();
                setInvited(null);
              }}
              next="Sign in"
              disabled={busy}
              onNext={() => {
                attempt(async () => {
                  await host.signIn(invited);
                  host.listPage();
                });
              }}
            />
          </>
        );
      case 'use':
        return (
          <UseScreen
            {...nav}
            use={plan.use}
            onUse={(use) => {
              setPlan((now) => withUse(now, use));
            }}
            canSolo={canChooseSolo(context)}
            {...(options.local_card === 'windows_off' || options.local_card === 'unavailable'
              ? { soloOff: SOLO_OFF[options.local_card] }
              : {})}
            here={here}
            onNext={() => {
              // The sentence about agents in folders stands beside this button (ADR-0123).
              setPlan(acknowledgeFolders);
              next();
            }}
          />
        );
      case 'elsewhere':
        return (
          <ElsewhereScreen
            {...nav}
            app
            team={plan.use === 'team'}
            here={here}
            canSolo={canChooseSolo(context)}
            onJoin={() => {
              setPath('join');
              open('join');
            }}
            onNext={() => {
              // Back on the card, where the sentence about agents in folders stands.
              setPlan((now) => withUse(now, 'solo'));
              open('use');
            }}
          />
        );
      case 'plugins':
        return (
          <PluginsScreen
            {...nav}
            chosen={plan.plugins}
            onChange={(plugins) => {
              setPlan((now) => ({ ...now, plugins }));
            }}
            publicAddress={false}
          />
        );
      case 'ai':
        return (
          <AiScreen
            {...nav}
            use="solo"
            app={{
              here,
              tools:
                tools === null
                  ? null
                  : CARDS.flatMap((card) =>
                      tools
                        .filter((tool) => tool.id === card)
                        .map((tool) => cardOf(tool, connecting)),
                    ),
              failed: lookFailed,
              onLook: () => {
                setLookFailed(null);
                look();
              },
              onConnect: connect,
              onCancel: () => {
                void host.cancelConnect().catch(() => undefined);
              },
            }}
            problem={problem}
            credentials={credentials}
            onCredentials={setCredentials}
            connected={[]}
            companyAccount={false}
            lost={false}
            payer={null}
            onPayer={() => undefined}
            accepted={false}
            onAccept={() => undefined}
            onNext={begin}
          />
        );
      default:
        return server === null ? null : <AppSettingUp host={host} state={server} />;
    }
  };

  const steps = server?.setup?.steps ?? [];
  const done =
    screen !== 'setup' || steps.length === 0
      ? 0
      : steps.filter((step) => step.state === 'done' || step.state === 'skipped').length /
        steps.length;
  return (
    <Shell screen={screen} progress={progress(done)}>
      {content()}
    </Shell>
  );
}
