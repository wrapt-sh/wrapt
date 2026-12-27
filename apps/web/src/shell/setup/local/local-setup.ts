import type { LocalSetupAnswers, LocalSetupBridge, LocalSetupStep } from '@/boot/desktop';
import type { PlatformApi } from '@/data/api';
import { sessionStore, type SessionStore } from '@/data/session';
import { runSetupPlan, type Decision } from '../apply/run-setup-plan';
import { keepProgress } from '../entry/progress';
import { acknowledgeFolders, blankPlan, blankSecrets, withUse } from '../plan/plan';
import type { SetupStepId } from '../plan/steps';

/** How often the page asks the app for the person's decision on a failed step (D2). */
export const DECISION_POLL_MS = 500;

export interface LocalSetupRun {
  /** The page's API: its requests carry the session store's CSRF token. */
  api: PlatformApi;
  bridge: LocalSetupBridge;
  answers: LocalSetupAnswers;
  /** The store the API reads the CSRF token from (default: the app's). */
  session?: SessionStore;
  /** Tests: the wait between polls, and the clock. */
  sleep?: (ms: number) => Promise<void>;
  now?: () => number;
}

const wait = (ms: number) =>
  new Promise<void>((resolve) => {
    setTimeout(resolve, ms);
  });

/** The app's name of a step: it has said "worktrees" since OV3b. */
const appStep = (id: SetupStepId): LocalSetupStep =>
  id === 'agents' ? 'worktrees' : (id as LocalSetupStep);

/**
 * The hidden page's work (OV3b D2): the setup of a new Wrapt on this Mac, for the desktop app.
 * The app's answers become a plan of "Just me, on this computer", which `runSetupPlan` applies.
 * It does not end setup: like a browser's tab, this webview keeps that everything is applied, so
 * `/setup`, where the app takes it next, asks for the first project, and that ends it (OV6c).
 *
 * Each step is reported to the app, whose screen shows it. A failed step waits for the person
 * (M2): the app's buttons store a decision, which the page polls every 500 ms. `retry` runs the
 * step again; `skip` is honoured for an optional step only. Folders are turned on only when the
 * sentence about them was acknowledged in this run of the app (M3).
 */
export async function runLocalSetup({
  api,
  bridge,
  answers,
  session = sessionStore,
  sleep = wait,
  now = Date.now,
}: LocalSetupRun): Promise<void> {
  const chosen = { ...withUse(blankPlan(), 'solo'), plugins: [...answers.plugins] };
  const plan = answers.worktreesAcknowledged ? acknowledgeFolders(chosen) : chosen;
  const decide = async (_id: SetupStepId, required: boolean): Promise<Decision> => {
    for (;;) {
      const decision = await bridge.decision();
      if (decision === 'retry') return { kind: 'retry' };
      if (decision === 'skip' && !required) return { kind: 'skip' };
      await sleep(DECISION_POLL_MS);
    }
  };
  await runSetupPlan({
    api,
    session,
    plan,
    secrets: {
      ...blankSecrets(),
      credentials: Object.fromEntries(answers.credentials.map((c) => [c.account, c.secret])),
    },
    report: (report) =>
      report.state === 'failed'
        ? bridge.step(appStep(report.id), 'failed', report.failure.reason)
        : bridge.step(appStep(report.id), report.state),
    decide,
    sleep,
    now,
  });
  keepProgress({ plan, screen: 'project', phase: 'applied', projectName: null, pasted: [] });
  await bridge.done();
}
