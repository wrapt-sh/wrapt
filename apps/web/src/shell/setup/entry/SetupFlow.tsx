import { useEffect, useMemo, useState, type ReactNode } from 'react';
import type { PlatformApi } from '@/data/api';
import { accountsToConnect, type ExistingSetup } from '../apply/run-setup-plan';
import { SettingUp } from '../apply/SettingUp';
import { Shell } from '../look/Shell';
import { canChooseSolo, nextScreen, setupFlow, type FlowContext } from '../plan/flow';
import { readInvites, type PeopleFact } from '../plan/people';
import {
  acknowledgeFolders,
  blankSecrets,
  withUse,
  type CredentialAccount,
  type PlanAccount,
  type ScreenId,
  type SetupPhase,
  type SetupPlan,
  type SetupSecrets,
  type Use,
} from '../plan/plan';
import { AccountScreen } from '../plan/screens/AccountScreen';
import { AgentsScreen } from '../plan/screens/AgentsScreen';
import { AiScreen } from '../plan/screens/AiScreen';
import { CodeScreen } from '../plan/screens/CodeScreen';
import { ElsewhereScreen } from '../plan/screens/ElsewhereScreen';
import { JoinScreen } from '../plan/screens/JoinScreen';
import { PeopleScreen } from '../plan/screens/PeopleScreen';
import { PluginsScreen } from '../plan/screens/PluginsScreen';
import { ReviewScreen } from '../plan/screens/ReviewScreen';
import { StartScreen, type StartPath } from '../plan/screens/StartScreen';
import { UseScreen } from '../plan/screens/UseScreen';
import { invitesWait } from '../plan/steps';
import { useFlow } from '../plan/use-flow';
import { BAD_ADDRESS_TEXT, joinTarget, OWN_ADDRESS_TEXT, setupCodeFrom } from './entry-api';
import { keepProgress } from './progress';

/** What a pending Wrapt already has, when a signed-in admin comes back to its setup. */
export interface ResumedSetup extends ExistingSetup {
  /** The accounts that work: those people hold, and those the company owns. */
  connected: { personal: readonly CredentialAccount[]; company: readonly CredentialAccount[] };
  /** Addresses with an invite that still works. */
  invited: readonly string[];
}

export interface FlowStart {
  plan: SetupPlan;
  screen: ScreenId;
  path: StartPath | null;
  /** The list runs at once: it was running when the page was reloaded. */
  applying?: boolean;
  /** Accounts whose login a reload lost. */
  pasted?: readonly CredentialAccount[];
  /** The page was reloaded in the middle of the questions. */
  reloaded?: boolean;
  /** The setup code of the link, kept for a setup session that runs out. */
  code?: string;
  codeError?: string | null;
}

export interface SetupFlowProps {
  api: PlatformApi;
  context: FlowContext;
  start: FlowStart;
  /** "this Mac". */
  here: string;
  /** Where Wrapt runs when it is not for "Just me, on this computer". */
  where: string;
  runsOn: ReactNode;
  publicAddress: boolean;
  facts: readonly PeopleFact[];
  /** The sign-in provider the server offers instead of a password. */
  provider?: string | null;
  signedIn?: boolean;
  existing?: ResumedSetup | undefined;
  /** This Wrapt's own address, which Join refuses. */
  ownOrigin: string;
  /** Opens a setup session with a typed code: `null`, or what is wrong. */
  onCode?: (code: string) => Promise<string | null>;
  onBringBack?: (() => void) | undefined;
  go: (to: string) => void;
  /** Continue under the finished list. */
  onDone: () => void;
}

const NOTHING: ResumedSetup = {
  companyAccount: false,
  anyAccount: false,
  foldersOn: false,
  connected: { personal: [], company: [] },
  invited: [],
};
const NO_ACCOUNT: PlanAccount = { name: '', email: '', team: '', viaProvider: false };

/**
 * The questions, then "Setting up" (ADR-0130 sections 2 and 3). Nothing is written to the server
 * before the list starts; a typed setup code only opens a setup session. The answers are kept in
 * the tab for a reload, the secrets only here, in memory.
 */
export function SetupFlow({
  api,
  context,
  start,
  here,
  where,
  runsOn,
  publicAddress,
  facts,
  provider = null,
  signedIn = false,
  existing = NOTHING,
  ownOrigin,
  onCode,
  onBringBack,
  go,
  onDone,
}: SetupFlowProps) {
  const [path, setPath] = useState(start.path);
  const [plan, setPlan] = useState(start.plan);
  const [secrets, setSecrets] = useState<SetupSecrets>(() => ({
    ...blankSecrets(),
    code: start.code ?? '',
  }));
  const [lost, setLost] = useState<readonly CredentialAccount[]>(start.pasted ?? []);
  const [codeText, setCodeText] = useState('');
  const [codeError, setCodeError] = useState(start.codeError ?? null);
  const [busy, setBusy] = useState(false);
  const [joinText, setJoinText] = useState('');
  const [joinError, setJoinError] = useState<string | null>(null);
  const [inviteText, setInviteText] = useState(() => start.plan.invites.join('\n'));
  const [done, setDone] = useState(0);

  const flow = useMemo(() => setupFlow(path ?? 'new', plan, context), [path, plan, context]);
  /** Whether the person may go past a screen: an answer may have been taken back since. */
  const answered = (id: ScreenId): boolean => {
    switch (id) {
      case 'use':
        return plan.use !== null;
      case 'ai':
        return (
          plan.use !== 'team' ||
          plan.payer === 'company_account' ||
          (plan.payer === 'pooled_seats' && plan.payerAccepted)
        );
      case 'account':
        return plan.account !== null && (plan.account.viaProvider || secrets.password !== '');
      default:
        return true;
    }
  };
  const { screen, open, next, nav, progress } = useFlow(
    flow,
    { screen: start.applying === true ? 'setup' : start.screen, cameTo: start.screen },
    answered,
  );

  const connected =
    plan.payer === 'company_account'
      ? existing.connected.company
      : [...existing.connected.personal, ...existing.connected.company];
  const accounts = accountsToConnect(secrets, []);

  // The list keeps its own progress, below.
  useEffect(() => {
    if (screen === 'setup' || path === 'join') return;
    keepProgress({
      plan,
      screen,
      phase: 'asking',
      projectName: null,
      pasted: accountsToConnect(secrets, []),
    });
  }, [plan, screen, path, secrets]);

  const keepApply = (phase: SetupPhase, pasted: readonly CredentialAccount[]) => {
    keepProgress({ plan, screen: 'setup', phase, projectName: null, pasted: [...pasted] });
  };

  const choose = (use: Use) => {
    setPlan((now) => withUse(now, use));
  };
  const submitCode = async () => {
    const code = setupCodeFrom(codeText);
    if (code === '' || busy || onCode === undefined) return;
    setBusy(true);
    const problem = await onCode(code);
    setBusy(false);
    setCodeError(problem);
    if (problem !== null) return;
    setSecrets((now) => ({ ...now, code }));
    open('use');
  };
  const join = () => {
    const target = joinTarget(joinText, ownOrigin);
    if (target.kind === 'go') go(target.url);
    else setJoinError(target.kind === 'own' ? OWN_ADDRESS_TEXT : BAD_ADDRESS_TEXT);
  };

  const content = () => {
    switch (screen) {
      case 'start':
        return (
          <StartScreen
            {...nav}
            path={path}
            onPath={setPath}
            link={
              onBringBack === undefined
                ? undefined
                : { label: 'Bring Wrapt back from a server', onSkip: onBringBack }
            }
            onNext={() => {
              open(path === 'join' ? 'join' : (nextScreen(flow, 'start') ?? 'use'));
            }}
          />
        );
      case 'join':
        return (
          <JoinScreen
            {...nav}
            value={joinText}
            onChange={(value) => {
              setJoinText(value);
              setJoinError(null);
            }}
            error={joinError}
            onNext={join}
          />
        );
      case 'code':
        return (
          <CodeScreen
            {...nav}
            value={codeText}
            onChange={(value) => {
              setCodeText(value);
              setCodeError(null);
            }}
            error={codeError}
            busy={busy}
            onNext={() => {
              void submitCode();
            }}
          />
        );
      case 'use':
        return (
          <UseScreen
            {...nav}
            use={plan.use}
            onUse={choose}
            canSolo={canChooseSolo(context)}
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
            team={plan.use === 'team'}
            here={here}
            onNext={() => {
              // Back on the card, where the sentence about agents in folders stands.
              choose('solo');
              open('use');
            }}
          />
        );
      case 'agents':
        return (
          <AgentsScreen
            {...nav}
            here={here}
            onNext={() => {
              setPlan(acknowledgeFolders);
              next();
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
            publicAddress={publicAddress}
          />
        );
      case 'ai':
        return (
          <AiScreen
            {...nav}
            use={plan.use ?? 'solo'}
            credentials={secrets.credentials}
            onCredentials={(credentials) => {
              setSecrets((now) => ({ ...now, credentials }));
              setLost([]);
            }}
            connected={connected}
            companyAccount={existing.companyAccount}
            lost={lost.length > 0}
            payer={plan.payer}
            onPayer={(payer) => {
              setPlan((now) => ({ ...now, payer }));
            }}
            accepted={plan.payerAccepted}
            onAccept={(payerAccepted) => {
              setPlan((now) => ({ ...now, payerAccepted }));
            }}
            onNext={() => {
              setLost([]);
              next();
            }}
          />
        );
      case 'account':
        return (
          <AccountScreen
            {...nav}
            team={plan.use === 'team'}
            account={plan.account ?? NO_ACCOUNT}
            onAccount={(account) => {
              setPlan((now) => ({ ...now, account }));
            }}
            password={secrets.password}
            onPassword={(password) => {
              setSecrets((now) => ({ ...now, password }));
            }}
            provider={provider}
            lost={start.reloaded === true}
          />
        );
      case 'people':
        return (
          <PeopleScreen
            {...nav}
            facts={facts}
            text={inviteText}
            onText={setInviteText}
            invited={existing.invited}
            waits={invitesWait(plan, accounts, existing.companyAccount)}
            onNext={() => {
              setPlan((now) => ({ ...now, invites: readInvites(inviteText).emails }));
              next();
            }}
            onSkip={() => {
              setInviteText('');
              setPlan((now) => ({ ...now, invites: [] }));
              next();
            }}
          />
        );
      case 'review':
        return (
          <ReviewScreen
            {...nav}
            plan={plan}
            accounts={accounts}
            connected={connected}
            companyAccount={existing.companyAccount}
            runsOn={runsOn}
            flow={flow}
            onGo={open}
          />
        );
      default: {
        const pasted = start.applying === true ? (start.pasted ?? []) : [];
        return (
          <SettingUp
            api={api}
            plan={plan}
            secrets={secrets}
            pasted={pasted}
            signedIn={signedIn}
            existing={existing}
            where={plan.use === 'solo' ? here : where}
            onStart={() => {
              keepApply('applying', accountsToConnect(secrets, pasted));
              setSecrets(blankSecrets());
            }}
            onProgress={setDone}
            onApplied={() => {
              keepApply('applied', []);
            }}
            onContinue={onDone}
            go={go}
          />
        );
      }
    }
  };

  return (
    <Shell screen={screen} progress={progress(done)}>
      {content()}
    </Shell>
  );
}
