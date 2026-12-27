import { useState, type SubmitEvent } from 'react';
import { Field, Head, PasswordInput } from '../../look/parts';
import { Nav } from '../../look/Shell';
import { personNameProblem, teamNameProblem } from '../names';
import { isEmail } from '../people';
import type { PlanAccount } from '../plan';
import type { ScreenNav } from './types';

/** The server's lower limit (`password_too_short`); its other rules answer in "Setting up". */
const PASSWORD_MIN = 12;

export interface AccountScreenProps extends ScreenNav {
  team: boolean;
  account: PlanAccount;
  onAccount: (account: PlanAccount) => void;
  password: string;
  onPassword: (password: string) => void;
  /** The sign-in provider the server has configured, if any. */
  provider: string | null;
  /** The page was reloaded: the password is asked again. */
  lost?: boolean;
}

/** "Create your account". Nothing is sent: the account is created in "Setting up". */
export function AccountScreen({
  team,
  account,
  onAccount,
  password,
  onPassword,
  provider,
  lost = false,
  onBack,
  onNext,
  dots,
}: AccountScreenProps) {
  const [tried, setTried] = useState(false);
  const { viaProvider } = account;
  const problems = {
    name: personNameProblem(account.name),
    email: isEmail(account.email.trim()) ? null : 'Type your email address.',
    password:
      viaProvider || password.length >= PASSWORD_MIN
        ? null
        : `Use at least ${String(PASSWORD_MIN)} characters.`,
    team: team ? teamNameProblem(account.team) : null,
  };
  const show = (problem: string | null) => (tried ? problem : null);
  const submit = (event: SubmitEvent<HTMLFormElement>) => {
    event.preventDefault();
    setTried(true);
    const first = (Object.keys(problems) as (keyof typeof problems)[]).find(
      (name) => problems[name] !== null,
    );
    if (first === undefined) onNext();
    else event.currentTarget.querySelector<HTMLElement>(`#setup-${first}`)?.focus();
  };
  return (
    <>
      <Head title="Create your account">
        You sign in with it on every device, and you run this Wrapt.
      </Head>
      <form noValidate className="contents" onSubmit={submit}>
        <div className="ob3-panel ob3-form">
          <Field
            id="setup-name"
            label="Your name"
            autoComplete="name"
            value={account.name}
            onValue={(name) => {
              onAccount({ ...account, name });
            }}
            error={show(problems.name)}
          />
          <Field
            id="setup-email"
            label="Email"
            type="email"
            autoComplete="username"
            value={account.email}
            onValue={(email) => {
              onAccount({ ...account, email });
            }}
            error={show(problems.email)}
          />
          {viaProvider ? null : (
            <PasswordInput
              id="setup-password"
              label="Password"
              value={password}
              onValue={onPassword}
              error={show(problems.password)}
            />
          )}
          {team ? (
            <Field
              id="setup-team"
              label="Team name"
              autoComplete="organization"
              value={account.team}
              onValue={(name) => {
                onAccount({ ...account, team: name });
              }}
              error={show(problems.team)}
            />
          ) : null}
          {provider === null ? null : (
            <label className="ob3-checkline wide">
              <input
                type="checkbox"
                checked={viaProvider}
                onChange={(event) => {
                  onAccount({ ...account, viaProvider: event.target.checked });
                }}
              />
              <span>
                Sign in with {provider} instead of a password. Setting up leaves this page once, and
                asks for your AI accounts again when you are back.
              </span>
            </label>
          )}
        </div>
        {lost && !viaProvider && password === '' ? (
          <p className="ob3-note">
            The page was reloaded. Type the password again: Wrapt keeps no copy until setup.
          </p>
        ) : null}
        <Nav onBack={onBack} dots={dots} />
      </form>
    </>
  );
}
