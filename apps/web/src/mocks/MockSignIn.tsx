import { Button } from '@wrapt/ui';
import { useId, useState, type SubmitEvent } from 'react';
import { MOCK_USERS } from './fixtures';

export interface MockSignInProps {
  /** The path to go to after sign-in (validated by the handler). */
  returnTo: string;
  /** Navigates to the return path; the boot's location adapter in the app. */
  navigate: (url: string) => void;
  /** Tests. */
  fetchImpl?: typeof fetch;
}

/**
 * The mock-mode sign-in page (plan D22). MSW cannot intercept document navigations, so in `mock`
 * mode `/auth/login` is this SPA page. It is the real login form: an email and a password,
 * posted with `fetch` to the mocked `POST /auth/password/sign-in`, as the real page posts it.
 */
export function MockSignIn({ returnTo, navigate, fetchImpl }: MockSignInProps) {
  const ids = useId();
  const [email, setEmail] = useState('');
  const [password, setPassword] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const submit = async (event: SubmitEvent) => {
    event.preventDefault();
    setBusy(true);
    setError(null);
    try {
      const doFetch = fetchImpl ?? ((input, init) => globalThis.fetch(input, init));
      const response = await doFetch('/auth/password/sign-in', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ email: email.trim(), password, return: returnTo }),
        credentials: 'same-origin',
      });
      if (!response.ok) throw new Error(`HTTP ${String(response.status)}`);
      const body = (await response.json().catch(() => null)) as { redirect?: string } | null;
      navigate(body?.redirect ?? returnTo);
    } catch {
      setError('The email address or password is not right.');
      setBusy(false);
    }
  };
  return (
    <main className="mx-auto grid min-h-screen w-[min(420px,100%)] content-center gap-4 p-4">
      <h1 className="text-xl font-semibold tracking-heading text-fg">Sign in to Wrapt</h1>
      <p className="text-md text-fg-2">
        Mock mode: no server is running. Sign in as a fictional person with any password; the
        session lives in this tab.
      </p>
      <form
        noValidate
        className="grid gap-3"
        onSubmit={(event) => {
          void submit(event);
        }}
      >
        <label htmlFor={`${ids}-email`} className="grid gap-1 text-md text-fg">
          Email
          <input
            id={`${ids}-email`}
            type="email"
            autoComplete="username"
            className="rounded-md border border-line bg-bg px-2 py-1.5"
            value={email}
            onChange={(event) => {
              setEmail(event.target.value);
            }}
          />
        </label>
        <label htmlFor={`${ids}-password`} className="grid gap-1 text-md text-fg">
          Password
          <input
            id={`${ids}-password`}
            type="password"
            autoComplete="current-password"
            className="rounded-md border border-line bg-bg px-2 py-1.5"
            value={password}
            onChange={(event) => {
              setPassword(event.target.value);
            }}
          />
        </label>
        <Button type="submit" variant="default" disabled={busy}>
          Sign in
        </Button>
      </form>
      {error && (
        <p role="alert" className="text-md text-bad-ink">
          {error}
        </p>
      )}
      {/* Deactivated people cannot sign in (ADR-0009); they exist for the directory. */}
      <p className="text-sm text-fg-2">
        Try{' '}
        {MOCK_USERS.filter((u) => u.status === 'active')
          .map(({ user }) => user.email)
          .join(', ')}
        .
      </p>
    </main>
  );
}
