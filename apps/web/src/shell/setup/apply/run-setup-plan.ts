import type { AiPayerView, Bootstrap, InviteList, SetAiPayer } from '@wrapt/api-client/platform';
import { ApiError, newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { sessionStore, type SessionStore } from '@/data/session';
import { PAYER_ACCEPT, PAYER_ACCEPT_REFERENCE } from '@/shell/first-invite/copy';
import {
  AuthError,
  createAdmin,
  createLocalOwner,
  exchangeSetup,
  getOptions,
  type FirstAdmin,
} from '@/shell/onboarding/public/auth-api';
import { completeSetupStep, fetchInstance, fetchSetupSteps } from '../api';
import { turnOnWorktrees } from '../local-runner';
import { inviteTeam, type InviteResult } from '../panel-api';
import type { CredentialAccount, SetupPlan, SetupSecrets, Use } from '../plan/plan';
import { ACCOUNT_ORDER, setupSteps, type SetupStepId } from '../plan/steps';
import { writePresetDefaults } from '../preset-defaults';
import { connectCredential } from './connect';
import { failureOf, SESSION_OVER, SIGN_IN, StepFailure, type FailureInfo } from './failure';
import { applyPlugins } from './plugins';

/** How long the runner may take to become available: the server installs the tools after `ready`. */
export const RUNNER_AVAILABLE_MS = 120_000;

/** The server's name for each use (`crates/modules/shell/impl/src/setup.rs`). */
export const PRESET_OF: Record<Use, FirstAdmin['preset']> = {
  solo: 'local',
  always: 'personal',
  team: 'company',
};

/** One change of one step. */
export type StepReport =
  | { id: SetupStepId; state: 'running' | 'done' | 'skipped' }
  | { id: SetupStepId; state: 'failed'; failure: FailureInfo };

/** What the person decided on a failed step, with what they typed there. */
export type Decision =
  | {
      kind: 'retry';
      code?: string;
      password?: string;
      email?: string;
      name?: string;
      team?: string;
      secret?: string;
    }
  | { kind: 'skip' };

/** What the server had before this run: a setup that was interrupted. */
export interface ExistingSetup {
  /** A seat that the company owns. */
  companyAccount: boolean;
  /** An AI account that works, whoever owns it. */
  anyAccount: boolean;
  foldersOn: boolean;
}

export interface SetupRun {
  /** The page's API: its requests carry the session store's CSRF token. */
  api: PlatformApi;
  plan: SetupPlan;
  /** Emptied as the run goes: each secret is dropped when its step is over. */
  secrets: SetupSecrets;
  report: (report: StepReport) => void | Promise<void>;
  /** Waits for the person after a failure; `required` has no way past the step. */
  decide: (id: SetupStepId, required: boolean) => Promise<Decision>;
  /** This browser is signed in: the account exists, and none is created. */
  signedIn?: boolean;
  existing?: ExistingSetup;
  /**
   * Accounts a login was pasted for before the page was reloaded. The login is gone with the
   * page, so an account that does not work yet asks for it again.
   */
  pasted?: readonly CredentialAccount[];
  /** Goes to the identity provider's sign-in; the page comes back to `/setup`. */
  leave?: (to: string) => void;
  /** The store the API reads the CSRF token from (default: the app's). */
  session?: SessionStore;
  /** Tests: the wait between polls, and the clock. */
  sleep?: (ms: number) => Promise<void>;
  now?: () => number;
}

export interface SetupResult {
  /** One result per invited address; the links are in this answer only and are never stored. */
  invites: InviteResult[];
  /** Addresses of the plan that had an invite already: their links were shown then. */
  invitedBefore: string[];
}

const wait = (ms: number) =>
  new Promise<void>((resolve) => {
    setTimeout(resolve, ms);
  });

/**
 * Does what the answers say (ADR-0130 section 3), on the new Wrapt, with the same APIs and the
 * same checks as Admin. The steps are the ones Review listed (`setupSteps`).
 *
 * - **A failed step waits** for the person: `retry` runs it again, with what they typed, and
 *   `skip` is taken for an optional step only.
 * - **Every step reads before it writes,** so a retry, or a whole second run after a reload,
 *   repeats nothing that is done.
 * - **Secrets** are dropped when their step is over and never appear in a reason.
 */
export async function runSetupPlan({
  api,
  plan,
  secrets,
  report,
  decide,
  signedIn = false,
  existing = { companyAccount: false, anyAccount: false, foldersOn: false },
  pasted = [],
  leave = (to) => {
    window.location.assign(to);
  },
  session = sessionStore,
  sleep = wait,
  now = Date.now,
}: SetupRun): Promise<SetupResult> {
  const accounts = accountsToConnect(secrets, pasted);
  const steps = setupSteps(plan, accounts, existing.companyAccount);
  const seen = new Set<string>();
  const remember = () => {
    for (const s of [secrets.code, secrets.password, ...Object.values(secrets.credentials)]) {
      if (s !== '') seen.add(s);
    }
  };
  const redact = (text: string) =>
    [...seen].reduce((out, secret) => out.replaceAll(secret, '…'), text);

  // What is done, kept across retries.
  const done = { session: false, defaults: false, plugins: false };
  const tried = { account: signedIn, code: '' };
  let account = plan.account;
  let userId = '';
  let invites: InviteResult[] = [];
  let invitedBefore: string[] = [];
  const outcome = new Map<SetupStepId, 'done' | 'skipped'>();
  const accountWorks = () => accounts.some((a) => outcome.get(`ai:${a}`) === 'done');

  const createAccount = async (): Promise<void> => {
    if (plan.use === 'solo' || plan.use === null) {
      await createLocalOwner(api);
      return;
    }
    const viaProvider = account?.viaProvider === true;
    const body: FirstAdmin = {
      email: account?.email ?? '',
      display_name: account?.name ?? '',
      preset: PRESET_OF[plan.use],
      ...(viaProvider ? { provider: true } : { password: secrets.password }),
    };
    let to: string;
    try {
      to = await createAdmin(api, body);
    } catch (error) {
      if (!(error instanceof AuthError) || error.kind !== 'invalid_or_expired') throw error;
      await openSetupSession();
      to = await createAdmin(api, body);
    }
    if (viaProvider) {
      leave(to);
      // The page is being replaced: nothing more runs here.
      await new Promise<never>(() => undefined);
    }
  };

  /**
   * The setup session ran out (an hour). Its code still works until the first administrator
   * exists, so it is exchanged once more; with an administrator it never is (ADR-0130 section 3).
   */
  const openSetupSession = async (): Promise<void> => {
    if ((await getOptions(api)).admin_exists) throw new StepFailure(SIGN_IN, 'sign-in');
    const code = secrets.code;
    if (code === '' || code === tried.code) throw new StepFailure(SESSION_OVER, 'code');
    try {
      await exchangeSetup(api, code);
    } catch (error) {
      if (error instanceof AuthError && error.kind === 'invalid_or_expired') {
        tried.code = code;
        throw new StepFailure(SESSION_OVER, 'code');
      }
      // The code was not judged (no answer, or a busy server), so the next try sends it again.
      throw error;
    }
    tried.code = code;
  };

  const startSession = async (): Promise<void> => {
    let bootstrap: Bootstrap | null = null;
    // A retry reads first: the account may exist, with this browser signed in, though the answer
    // of the first try never arrived.
    if (tried.account) bootstrap = await readBootstrap(api);
    if (bootstrap === null) {
      if (signedIn) throw new StepFailure(SIGN_IN, 'sign-in');
      tried.account = true;
      await createAccount();
      bootstrap = await api.getBootstrap();
    }
    session.getState().setSession({
      csrfToken: bootstrap.csrf_token,
      userId: bootstrap.user.id,
      role: bootstrap.role,
    });
    userId = bootstrap.user.id;
  };

  const setUpAccount = async (): Promise<void> => {
    if (!done.session) {
      await startSession();
      done.session = true;
      secrets.code = '';
      secrets.password = '';
    }
    if (!done.defaults) {
      const instance = unwrap(await fetchInstance(api));
      if (!instance.preset_applied) {
        const preset = instance.preset ?? PRESET_OF[plan.use ?? 'solo'];
        const team = plan.use === 'team' ? (account?.team.trim() ?? '') : '';
        await writePresetDefaults(api, preset, team === '' ? null : team);
      }
      done.defaults = true;
    }
    if (!done.plugins) {
      await applyPlugins(api, plan.plugins);
      done.plugins = true;
    }
  };

  const savePayer = async (): Promise<void> => {
    const path = '/api/v1/admin/ai-payer';
    const view = unwrap(await api.request<AiPayerView>('GET', path));
    if (plan.payer === null || view.choice === plan.payer) return;
    const body: SetAiPayer = {
      choice: plan.payer,
      ...(plan.payer === 'pooled_seats' && plan.payerAccepted
        ? { acceptance: { note: PAYER_ACCEPT, reference: PAYER_ACCEPT_REFERENCE } }
        : {}),
    };
    unwrap(
      await api.request<AiPayerView>('PATCH', path, {
        body,
        contentType: 'application/merge-patch+json',
        idempotencyKey: newIdempotencyKey(),
      }),
    );
  };

  const sendInvites = async (): Promise<void> => {
    const open = await openInvites(api);
    const emails = plan.invites.filter((email) => !open.has(email));
    invitedBefore = plan.invites.filter((email) => open.has(email));
    if (emails.length === 0) return;
    const answer = await inviteTeam(api, { emails, role: 'member' }, newIdempotencyKey());
    invites = answer.results;
  };

  const finish = async (): Promise<void> => {
    const finished = new Set([
      'plugins',
      ...(plan.use === 'always' || plan.use === 'team' ? ['sign_in'] : []),
      ...(outcome.get('agents') === 'done' || existing.foldersOn ? ['runner'] : []),
      ...(accountWorks() || existing.anyAccount ? ['ai'] : []),
    ]);
    for (const step of unwrap(await fetchSetupSteps(api)).items) {
      if (finished.has(step.id) && step.state === 'todo') {
        await completeSetupStep(api, step.id, newIdempotencyKey());
      }
    }
  };

  const work = (id: SetupStepId): Promise<unknown> => {
    switch (id) {
      case 'account':
        return setUpAccount();
      case 'agents':
        return turnOnWorktrees(api, { availableWithinMs: RUNNER_AVAILABLE_MS, sleep, now });
      case 'payer':
        return savePayer();
      case 'invites':
        return sendInvites();
      case 'finish':
        return finish();
      default: {
        const name = id.slice('ai:'.length) as CredentialAccount;
        const sharing = plan.payer === 'company_account' ? 'org_seat' : 'personal';
        return connectCredential(api, userId, name, secrets.credentials[name] ?? '', sharing);
      }
    }
  };

  /** Takes what the person typed beside "Try again". */
  const take = (id: SetupStepId, decision: Extract<Decision, { kind: 'retry' }>) => {
    if (decision.code !== undefined) {
      secrets.code = decision.code;
      // Typed on purpose: it is sent, also when it is the same one.
      tried.code = '';
    }
    if (decision.password !== undefined) secrets.password = decision.password;
    if (account !== null) {
      const { email = account.email, name = account.name, team = account.team } = decision;
      account = { ...account, email, name, team };
    }
    if (decision.secret !== undefined && id.startsWith('ai:')) {
      secrets.credentials[id.slice('ai:'.length) as CredentialAccount] = decision.secret;
    }
    remember();
  };

  const drop = (id: SetupStepId) => {
    if (id.startsWith('ai:')) {
      secrets.credentials = Object.fromEntries(
        Object.entries(secrets.credentials).filter(([name]) => `ai:${name}` !== id),
      );
    }
  };

  /** The company has no account after all, so the server would refuse both of these. */
  const pointless = (id: SetupStepId): boolean =>
    (id === 'payer' || id === 'invites') &&
    plan.payer === 'company_account' &&
    !existing.companyAccount &&
    !accountWorks();

  remember();
  for (const { id, required } of steps) {
    if (pointless(id)) {
      outcome.set(id, 'skipped');
      await report({ id, state: 'skipped' });
      continue;
    }
    while (!outcome.has(id)) {
      await report({ id, state: 'running' });
      try {
        await work(id);
        outcome.set(id, 'done');
      } catch (error) {
        const { reason, ask } = failureOf(id, error);
        await report({ id, state: 'failed', failure: { reason: redact(reason), ask } });
        let decision = await decide(id, required);
        while (decision.kind === 'skip' && required) decision = await decide(id, required);
        if (decision.kind === 'skip') outcome.set(id, 'skipped');
        else take(id, decision);
      }
    }
    drop(id);
    await report({ id, state: outcome.get(id) ?? 'done' });
  }
  return { invites, invitedBefore };
}

/** The accounts one run connects: those with a login, and those whose login a reload lost. */
export const accountsToConnect = (
  secrets: SetupSecrets,
  pasted: readonly CredentialAccount[],
): CredentialAccount[] =>
  ACCOUNT_ORDER.filter((a) => (secrets.credentials[a] ?? '') !== '' || pasted.includes(a));

/** The bootstrap of this browser's session, or `null` when it has none. */
async function readBootstrap(api: PlatformApi): Promise<Bootstrap | null> {
  try {
    return await api.getBootstrap();
  } catch (error) {
    if (error instanceof ApiError && error.kind === 'unauthenticated') return null;
    throw error;
  }
}

/** The addresses with an invite that still works. */
export async function openInvites(api: PlatformApi): Promise<Set<string>> {
  const open = new Set<string>();
  let cursor: string | undefined;
  do {
    const page: InviteList = unwrap(
      await api.request<InviteList>('GET', '/api/v1/admin/invites', {
        query: { limit: 100, state: 'pending', cursor },
      }),
    );
    for (const invite of page.items) open.add(invite.email);
    cursor = page.next_cursor ?? undefined;
  } while (cursor !== undefined);
  return open;
}
