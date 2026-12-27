import { useQuery } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { useState } from 'react';
import { isStepUpRequired, StepUpPrompt } from '@/shell/auth/StepUp';
import { NotFound } from '@/shell/frame/NotFound';
import { useShellServices } from '@/shell/services';
import { DoneScreen } from './after/DoneScreen';
import { ProjectScreen } from './after/ProjectScreen';
import { computerWord } from './computer';
import { forgetProgress, keepProgress, readProgress } from './entry/progress';
import { resumedQuery, type Resumed } from './entry/resumed';
import { RunsOn } from './entry/RunsOn';
import { SetupFlow, type FlowStart } from './entry/SetupFlow';
import { Head, Line } from './look/parts';
import { Nav, Shell } from './look/Shell';
import { isLoopbackUrl, isPublicUrl } from './loopback';
import { screenAfterReload, setupFlow, type FlowContext } from './plan/flow';
import { blankPlan, type SetupProgress, type Use } from './plan/plan';
import { setupInstanceQuery } from './queries';
import { presetUse } from './preset-use';
import { SETUP_PATH } from './state';

type View = 'questions' | 'project' | 'done';

/**
 * `/setup` for a signed-in admin (ADR-0130, plan D3). While setup is pending it goes on where
 * this tab was: the list that was running, or the first project once the list is done. With no
 * answers in this tab it asks the questions again, filled in with what the server has. Anybody
 * else, and an instance whose setup is complete, gets the ordinary Not found page, which says
 * nothing about setup; only the tab that finished setup still shows Done until it is left.
 */
export function SetupPage() {
  const { user, setup } = useShellServices();
  const navigate = useNavigate();
  const [kept] = useState(readProgress);
  const [view, setView] = useState<View | null>(() => {
    if (user.role !== 'admin') return null;
    if (setup?.isPending() ?? false) return kept?.phase === 'applied' ? 'project' : 'questions';
    return kept?.phase === 'finished' ? 'done' : null;
  });
  const here = `this ${computerWord()}`;

  /** Keeps where the tab is, with whatever it has of the plan. */
  const keep = (change: Partial<SetupProgress>) => {
    const now = readProgress() ?? kept;
    keepProgress({
      plan: now?.plan ?? blankPlan(),
      screen: 'project',
      phase: 'applied',
      projectName: now?.projectName ?? null,
      pasted: [],
      ...change,
    });
  };

  if (view === null) {
    return (
      <main id="main" tabIndex={-1} className="min-h-screen bg-bg outline-none">
        <NotFound />
      </main>
    );
  }
  if (view === 'questions') {
    return (
      <Questions
        here={here}
        kept={kept}
        onDone={() => {
          setView('project');
        }}
      />
    );
  }
  if (view === 'project') {
    return (
      <Shell screen="project" progress={0.9}>
        <Project
          planned={kept?.plan.use ?? null}
          typed={kept?.projectName ?? null}
          onTyped={(projectName) => {
            keep({ projectName });
          }}
          onDone={() => {
            keep({ phase: 'finished', screen: 'done', projectName: null });
            setView('done');
          }}
        />
      </Shell>
    );
  }
  return (
    <Shell screen="done" progress={1}>
      <DoneScreen
        here={here}
        onLeave={forgetProgress}
        onOpen={() => {
          forgetProgress();
          void navigate({ to: '/' });
        }}
      />
    </Shell>
  );
}

/** The project screen, once the server said how this Wrapt is used. */
function Project({
  planned,
  ...props
}: {
  planned: Use | null;
  typed: string | null;
  onTyped: (name: string) => void;
  onDone: () => void;
}) {
  const { api } = useShellServices();
  const instance = useQuery({ ...setupInstanceQuery(api), retry: false });
  if (instance.isPending) return <Loading />;
  return <ProjectScreen use={presetUse(instance.data?.preset) ?? planned} {...props} />;
}

const Loading = () => (
  <p role="status" className="ob3-note">
    Loading…
  </p>
);

function Questions({
  here,
  kept,
  onDone,
}: {
  here: string;
  kept: SetupProgress | null;
  onDone: () => void;
}) {
  const { api, user } = useShellServices();
  // Read once, when the page opens. A later read, such as the one after a visit to a provider's key
  // page, must not take the answers, the pasted logins or the running list off the screen.
  const [first, setFirst] = useState<Resumed | null>(null);
  const resumed = useQuery({
    ...resumedQuery(api, user.id),
    retry: false,
    enabled: first === null,
  });
  if (first !== null) return <Loaded here={here} kept={kept} first={first} onDone={onDone} />;
  if (resumed.isError) {
    return (
      <Shell screen="error" progress={0}>
        <Head mark="warn" title="Setup could not be loaded" />
        {isStepUpRequired(resumed.error) ? (
          <StepUpPrompt returnTo={SETUP_PATH} />
        ) : (
          <>
            <Line tone="bad">Wrapt did not answer. Your setup is still there.</Line>
            <Nav
              next="Try again"
              onNext={() => {
                void resumed.refetch();
              }}
            />
          </>
        )}
      </Shell>
    );
  }
  if (resumed.data !== undefined && !resumed.isFetching) setFirst(resumed.data);
  return (
    <Shell screen="loading" progress={0}>
      <Loading />
    </Shell>
  );
}

function Loaded({
  here,
  kept,
  first,
  onDone,
}: {
  here: string;
  kept: SetupProgress | null;
  first: Resumed;
  onDone: () => void;
}) {
  const { api } = useShellServices();
  // What the server had when the page was opened: the list changes it while it runs.
  const [now] = useState(first);
  const { href, host, origin } = window.location;
  const loopback = isLoopbackUrl(href);
  const [context] = useState<FlowContext>(() => ({
    // The server proves "this computer" only before there is an account; a loopback address is
    // the closest a signed-in page has, and only a Wrapt without a recorded use asks.
    local: loopback,
    loopback,
    code: false,
    resumed: { use: now.use, foldersOn: now.existing.foldersOn },
  }));
  const [start] = useState(() => startOf(now, kept, context));
  return (
    <SetupFlow
      api={api}
      context={context}
      start={start}
      here={here}
      where="this server"
      runsOn={<RunsOn where="this server" host={host} />}
      publicAddress={isPublicUrl(href)}
      facts={now.facts}
      signedIn
      existing={now.existing}
      ownOrigin={origin}
      go={(to) => {
        window.location.assign(to);
      }}
      onDone={onDone}
    />
  );
}

/** The answers of this tab while they fit the server's recorded use, else the server's own. */
function startOf(now: Resumed, kept: SetupProgress | null, context: FlowContext): FlowStart {
  const fits =
    kept !== null && kept.plan.use !== null && (now.use === null || now.use === kept.plan.use);
  if (!fits) {
    return {
      plan: now.plan,
      screen: setupFlow('new', now.plan, context)[0] ?? 'plugins',
      path: 'new',
    };
  }
  const flow = setupFlow('new', kept.plan, context);
  return {
    plan: kept.plan,
    screen: screenAfterReload(flow, kept),
    path: 'new',
    applying: kept.phase === 'applying',
    pasted: kept.pasted,
    reloaded: true,
  };
}
