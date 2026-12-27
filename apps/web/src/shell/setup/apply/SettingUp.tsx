import { useEffect, useRef, useState } from 'react';
import type { PlatformApi } from '@/data/api';
import { stepUpHref } from '@/shell/auth/StepUp';
import { CopyButton, Field, Head, PasswordInput, Problem, Soft } from '../look/parts';
import { Nav } from '../look/Shell';
import { Steps, type StepState } from '../look/Steps';
import type { InviteResult } from '../panel-api';
import { readPaste, type AiCard } from '../plan/credentials';
import { personNameProblem, teamNameProblem } from '../plan/names';
import { isEmail } from '../plan/people';
import type { CredentialAccount, SetupPlan, SetupSecrets } from '../plan/plan';
import { setupSteps, type SetupStep, type SetupStepId } from '../plan/steps';
import { setupCodeFrom } from '../entry/entry-api';
import { SETUP_PATH } from '../state';
import { LOGIN_LOST } from './connect';
import type { FailureAsk, FailureInfo } from './failure';
import {
  accountsToConnect,
  runSetupPlan,
  type Decision,
  type ExistingSetup,
  type SetupResult,
  type SetupRun,
} from './run-setup-plan';

/** The card whose rules read a login for this account again. */
const CARD_OF: Record<CredentialAccount, AiCard> = {
  claude: 'claude',
  codex: 'codex',
  'opencode-anthropic': 'opencode',
  'opencode-openai': 'opencode',
};

/** What is typed in a field that shows its own problem. */
const OWN_FIELD: ReadonlySet<FailureAsk> = new Set(['password', 'email', 'name', 'team']);

const signInHref = `/login?return=${encodeURIComponent(SETUP_PATH)}`;

export interface SettingUpProps {
  api: PlatformApi;
  plan: SetupPlan;
  /** Copied at the start; the caller drops its own copy in `onStart`. */
  secrets: SetupSecrets;
  /** Accounts whose login a reload lost. */
  pasted?: readonly CredentialAccount[];
  signedIn?: boolean;
  existing?: ExistingSetup;
  /** "this Mac" or "this server". */
  where: string;
  /** The list starts now, before its first request. */
  onStart?: () => void;
  /** How much of the list is done, 0 to 1: the glow. */
  onProgress?: (done: number) => void;
  /** The list is done; the person is still reading it. */
  onApplied?: () => void;
  /** Continue, after the list is done. */
  onContinue: () => void;
  go: (to: string) => void;
  /** Tests: the work (default {@link runSetupPlan}). */
  run?: (run: SetupRun) => Promise<SetupResult>;
}

/** "Setting up Wrapt on …": the list of steps and nothing else. */
export function SettingUp({
  api,
  plan,
  secrets,
  pasted = [],
  signedIn = false,
  existing,
  where,
  onStart,
  onProgress,
  onApplied,
  onContinue,
  go,
  run = runSetupPlan,
}: SettingUpProps) {
  // Fixed at the start: the run empties the secrets, and the list must not shrink with them.
  const [steps] = useState<readonly SetupStep[]>(() =>
    setupSteps(plan, accountsToConnect(secrets, pasted), existing?.companyAccount),
  );
  const [states, setStates] = useState<ReadonlyMap<SetupStepId, StepState>>(() => new Map());
  const [failure, setFailure] = useState<(FailureInfo & { id: SetupStepId }) | null>(null);
  const [result, setResult] = useState<SetupResult | null>(null);
  const decide = useRef<((decision: Decision) => void) | null>(null);
  const started = useRef(false);

  useEffect(() => {
    // The work starts once per page, whatever the effect does (React runs it twice in development).
    if (started.current) return;
    started.current = true;
    let over = 0;
    const own = { ...secrets, credentials: { ...secrets.credentials } };
    onStart?.();
    void run({
      api,
      plan,
      secrets: own,
      pasted,
      signedIn,
      ...(existing === undefined ? {} : { existing }),
      leave: go,
      report: (report) => {
        setStates((now) => new Map(now).set(report.id, report.state));
        setFailure(report.state === 'failed' ? { id: report.id, ...report.failure } : null);
        if (report.state === 'done' || report.state === 'skipped') {
          over += 1;
          onProgress?.(over / steps.length);
        }
      },
      decide: () =>
        new Promise<Decision>((resolve) => {
          decide.current = resolve;
        }),
    }).then((answer) => {
      setResult(answer);
      onApplied?.();
    });
  });

  const answer = (decision: Decision) => {
    const resolve = decide.current;
    decide.current = null;
    resolve?.(decision);
  };

  const failed = steps.find((s) => s.id === failure?.id);
  const passed = [...states.values()].includes('skipped');
  return (
    <>
      {result !== null ? (
        <Head mark="check" title={`Wrapt is set up on ${where}`}>
          {passed
            ? 'What you left out is in Admin, for later.'
            : 'Everything you chose is in place.'}
        </Head>
      ) : (
        <Head
          {...(failure === null ? {} : { mark: 'warn' as const })}
          title={`Setting up Wrapt on ${where}`}
        >
          Keep this tab open until the list is done.
        </Head>
      )}
      <Steps
        steps={steps.map(({ id, title }) => ({ id, title, state: states.get(id) ?? 'todo' }))}
        finished={result !== null}
        solo={plan.use === 'solo'}
        trouble={
          failure === null || failed === undefined ? null : (
            <StepTrouble
              key={failure.reason}
              step={failed}
              failure={failure}
              onDecision={answer}
              go={go}
            />
          )
        }
      />
      {result === null ? null : (
        <>
          <InviteLinks result={result} />
          <Nav onNext={onContinue} />
        </>
      )}
    </>
  );
}

interface StepTroubleProps {
  step: SetupStep;
  failure: FailureInfo;
  onDecision: (decision: Decision) => void;
  go: (to: string) => void;
}

/** What went wrong, under the step's line, with what the step needs to go on. */
function StepTrouble({ step, failure, onDecision, go }: StepTroubleProps) {
  const { reason, ask } = failure;
  const [text, setText] = useState('');
  const [problem, setProblem] = useState<string | null>(null);
  const account = step.id.startsWith('ai:')
    ? (step.id.slice('ai:'.length) as CredentialAccount)
    : null;

  const retry = () => {
    switch (ask) {
      case 'code': {
        const code = setupCodeFrom(text);
        if (code === '') setProblem('Type the setup code.');
        else onDecision({ kind: 'retry', code });
        return;
      }
      case 'password':
        if (text === '') setProblem('Type another password.');
        else onDecision({ kind: 'retry', password: text });
        return;
      case 'email': {
        const email = text.trim();
        if (isEmail(email)) onDecision({ kind: 'retry', email });
        else setProblem('Type your email address.');
        return;
      }
      case 'name':
      case 'team': {
        const wrong = ask === 'name' ? personNameProblem(text) : teamNameProblem(text);
        if (wrong === null) onDecision({ kind: 'retry', [ask]: text.trim() });
        else setProblem(wrong);
        return;
      }
      case 'credential': {
        if (account === null) return;
        // Left empty, the same login is tried again: its account may have been topped up.
        if (text.trim() === '' && reason !== LOGIN_LOST) {
          onDecision({ kind: 'retry' });
          return;
        }
        const read = readPaste(CARD_OF[account], text);
        if ('problem' in read) setProblem(read.problem);
        else if (read.account !== account) {
          setProblem(
            account === 'opencode-anthropic'
              ? 'This is an OpenAI API key. Paste the Anthropic one here.'
              : 'This is an Anthropic API key. Paste the OpenAI one here.',
          );
        } else onDecision({ kind: 'retry', secret: read.secret });
        return;
      }
      default:
        onDecision({ kind: 'retry' });
    }
  };
  const change = (value: string) => {
    setText(value);
    setProblem(null);
  };
  const errorId = 'setup-trouble-error';
  const bad = problem === null ? {} : { 'aria-invalid': true, 'aria-describedby': errorId };
  const inputProps = {
    autoComplete: 'off',
    spellCheck: false,
    value: text,
    onChange: (event: React.ChangeEvent<HTMLInputElement>) => {
      change(event.target.value);
    },
    ...bad,
  };

  return (
    <form
      noValidate
      className="ob3-do"
      onSubmit={(event) => {
        event.preventDefault();
        retry();
      }}
    >
      <p className="ob3-nowd" role="alert">
        {reason}
      </p>
      {ask === 'code' ? (
        <div className="ob3-coderow">
          <input
            className="input mono"
            aria-label="Setup code"
            placeholder="wsetup_..."
            {...inputProps}
          />
          <Soft strong type="submit">
            Continue
          </Soft>
        </div>
      ) : ask === 'credential' ? (
        <div className="ob3-coderow">
          <input
            type="password"
            className="input mono"
            aria-label="Login"
            placeholder="Paste it again"
            {...inputProps}
          />
          <Soft strong type="submit">
            Try again
          </Soft>
        </div>
      ) : ask === 'password' ? (
        <PasswordInput
          id="setup-password-again"
          label="Another password"
          value={text}
          onValue={change}
          error={problem}
        />
      ) : ask === 'email' ? (
        <Field
          id="setup-email-again"
          label="Email"
          type="email"
          value={text}
          onValue={change}
          error={problem}
        />
      ) : ask === 'name' || ask === 'team' ? (
        <Field
          id="setup-name-again"
          label={ask === 'name' ? 'Your name' : 'Team name'}
          autoComplete={ask === 'name' ? 'name' : 'organization'}
          value={text}
          onValue={change}
          error={problem}
        />
      ) : null}
      {problem === null || OWN_FIELD.has(ask) ? null : <Problem id={errorId}>{problem}</Problem>}
      <div className="ob3-btns">
        {ask === 'sign-in' || ask === 'step-up' ? (
          <Soft
            strong
            onClick={() => {
              go(ask === 'sign-in' ? signInHref : stepUpHref(SETUP_PATH));
            }}
          >
            {ask === 'sign-in' ? 'Sign in' : 'Sign in again'}
          </Soft>
        ) : ask === 'code' || ask === 'credential' ? null : (
          <Soft strong type="submit">
            Try again
          </Soft>
        )}
        {step.required ? null : (
          <Soft
            onClick={() => {
              onDecision({ kind: 'skip' });
            }}
          >
            Continue without it
          </Soft>
        )}
      </div>
    </form>
  );
}

const linkOf = (invite: InviteResult): string | null =>
  invite.outcome === 'invited' && typeof invite.link === 'string' ? invite.link : null;

/** What became of an address that got no link. */
const OUTCOME: Partial<Record<InviteResult['outcome'], string>> = {
  already_a_user: 'Has an account here already',
  invite_pending: 'Was invited already',
};

/** The invite links: shown here, once, and kept nowhere (plan D8). */
function InviteLinks({ result }: { result: SetupResult }) {
  const { invites, invitedBefore } = result;
  if (invites.length === 0 && invitedBefore.length === 0) return null;
  const links = invites.flatMap((invite) => linkOf(invite) ?? []);
  return (
    <section className="ob3-links" aria-label="Invite links">
      <div className="ob3-lab">
        {links.length === 0 ? 'People' : 'Links to send'}
        <span className="faint">
          {links.length === 0
            ? 'You can make new links in Admin › Users.'
            : 'Shown only here. You can make new ones in Admin › Users.'}
        </span>
        {links.length < 2 ? null : (
          <CopyButton
            label="Copy all"
            text={invites
              .flatMap((invite) => {
                const link = linkOf(invite);
                return link === null ? [] : [`${invite.email}: ${link}`];
              })
              .join('\n')}
          />
        )}
      </div>
      <div className="ob3-list">
        {invites.map((invite) => {
          const link = linkOf(invite);
          return (
            <div key={invite.email} className="ob3-lrow">
              <span className="ob3-lt">
                <b>{invite.email}</b>
                {link === null ? (
                  <span>{OUTCOME[invite.outcome] ?? 'Could not be invited'}</span>
                ) : (
                  <span className="mono">{link}</span>
                )}
              </span>
              {link === null ? null : (
                <CopyButton text={link} name={`Copy the link for ${invite.email}`} />
              )}
            </div>
          );
        })}
        {invitedBefore.map((email) => (
          <div key={email} className="ob3-lrow">
            <span className="ob3-lt">
              <b>{email}</b>
              <span>Was invited already</span>
            </span>
          </div>
        ))}
      </div>
    </section>
  );
}
