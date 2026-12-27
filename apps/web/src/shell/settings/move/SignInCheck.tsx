import { Button, Pill } from '@wrapt/ui';
import { useState } from 'react';
import { WriteGate } from '@/shell/states/WriteGate';
import type { MoveChecks, MoveMethod, MovePerson, MoveProvider } from './api';
import { Note, Panel, Row, Tick } from './ui';

const ROLE: Readonly<Partial<Record<string, string>>> = {
  admin: 'Administrator',
  member: 'Member',
  guest: 'Guest',
};

/** The name of a way to sign in, as the mockup's "Signs in with" column shows it. */
export function methodLabel(method: MoveMethod): string {
  switch (method.kind) {
    case 'password':
      return 'Password';
    case 'passkey':
      return 'Passkey';
    case 'google':
      return 'Google';
    case 'magic_link':
      return 'Email link';
    default:
      return method.name ?? 'Single sign-on';
  }
}

function WayIn({ person }: { person: MovePerson }) {
  if (person.way_in === 'blocked') {
    return (
      <span className="inline-flex items-center gap-2">
        <Tick ok={false} />
        No way in
      </span>
    );
  }
  if (person.way_in === 'one_time_link') {
    return (
      <span className="inline-flex items-center gap-2">
        <Tick ok />
        One-time link
      </span>
    );
  }
  const method = person.method;
  const text =
    method === undefined || method === null
      ? 'Keeps working'
      : method.kind === 'password'
        ? 'Password keeps working'
        : `${methodLabel(method)}, tested`;
  return (
    <span className="inline-flex items-center gap-2">
      <Tick ok />
      {text}
    </span>
  );
}

const TH = 'px-2.5 py-1.5 text-left font-medium whitespace-nowrap text-fg-2';
const TD = 'px-2.5 py-2 align-middle';

function PersonRow({
  person,
  busy,
  onDeactivate,
}: {
  person: MovePerson;
  busy: boolean;
  onDeactivate: (id: string) => void;
}) {
  const [asking, setAsking] = useState(false);
  return (
    <tr className="border-t border-line">
      <td className={TD}>
        <b className="font-medium">{person.name}</b>{' '}
        <span className="rounded-sm bg-sunken px-1.5 py-0.5 text-2xs text-fg-2">
          {ROLE[person.role] ?? person.role}
        </span>
      </td>
      <td className={TD}>{person.current.map(methodLabel).join(', ') || 'Nothing yet'}</td>
      <td className={TD}>
        <WayIn person={person} />
      </td>
      <td className={TD}>
        {person.way_in !== 'blocked' ? null : asking ? (
          <div className="flex flex-wrap items-center gap-2">
            <span>Deactivate {person.name}? They can no longer sign in.</span>
            <WriteGate>
              {(disabled) => (
                <Button
                  size="sm"
                  disabled={disabled || busy}
                  onClick={() => {
                    onDeactivate(person.user_id);
                    setAsking(false);
                  }}
                >
                  Deactivate
                </Button>
              )}
            </WriteGate>
            <Button
              variant="ghost"
              size="sm"
              onClick={() => {
                setAsking(false);
              }}
            >
              Cancel
            </Button>
          </div>
        ) : (
          <div className="flex flex-wrap items-center gap-2">
            <WriteGate>
              {(disabled) => (
                <Button
                  size="sm"
                  disabled={disabled || busy}
                  aria-label={`Deactivate ${person.name}`}
                  onClick={() => {
                    setAsking(true);
                  }}
                >
                  Deactivate
                </Button>
              )}
            </WriteGate>
            <span className="text-fg-2">or turn on password sign-in (Admin → Sign-in)</span>
          </div>
        )}
      </td>
    </tr>
  );
}

function ProviderRow({
  provider,
  origin,
  waiting,
  busy,
  onTest,
}: {
  provider: MoveProvider;
  origin: string;
  /** The test opened in another tab and has not passed yet. */
  waiting: boolean;
  busy: boolean;
  onTest: (id: string) => void;
}) {
  return (
    <Row
      actions={
        <>
          {provider.tested ? <Pill variant="run">Passed</Pill> : <Pill>Not tested</Pill>}
          <WriteGate>
            {(disabled) => (
              <Button
                size="sm"
                disabled={disabled || busy || !provider.testable}
                aria-label={`Test ${provider.name} at the new address`}
                onClick={() => {
                  onTest(provider.id);
                }}
              >
                Test at the new address
              </Button>
            )}
          </WriteGate>
        </>
      }
      below={
        !provider.testable ? (
          <Note tone="warn">
            {provider.name} is not set up at {origin} yet, so it cannot be tested there. Add it on
            the server, or turn on password sign-in for the people who use it.
          </Note>
        ) : waiting && !provider.tested ? (
          <Note>
            Finish the sign-in in the tab that opened. This page updates when the test passes.
          </Note>
        ) : undefined
      }
    >
      <b className="font-medium">{provider.name}</b>
      <span className="text-fg-2">
        {provider.file_configured
          ? `At ${origin} · its credentials come from the server's configuration file`
          : `At ${origin}`}
      </span>
    </Row>
  );
}

/** "Sign-in at the new address" (mockup `mvSignin`): who would be locked out, and the providers. */
export function SignInCheck({
  signIn,
  origin,
  busy,
  waitingProvider,
  onDeactivate,
  onTest,
}: {
  signIn: MoveChecks['sign_in'];
  origin: string;
  busy: boolean;
  waitingProvider: string | null;
  onDeactivate: (id: string) => void;
  onTest: (id: string) => void;
}) {
  return (
    <Panel
      title="Sign-in at the new address"
      hint={`Passkeys do not carry over. Password sign-in is ${signIn.password_on_after_move ? 'on' : 'off'}.`}
    >
      <div className="overflow-x-auto">
        <table className="w-full border-collapse text-[13px]">
          <thead>
            <tr>
              <th className={TH}>Person</th>
              <th className={TH}>Signs in with</th>
              <th className={TH}>At the new address</th>
              <th className={TH}>
                <span className="sr-only">Actions</span>
              </th>
            </tr>
          </thead>
          <tbody>
            {signIn.people.map((person) => (
              <PersonRow
                key={person.user_id}
                person={person}
                busy={busy}
                onDeactivate={onDeactivate}
              />
            ))}
          </tbody>
        </table>
      </div>
      {signIn.admin_has_way_in ? null : (
        <Note tone="bad">
          No administrator would be able to sign in at the new address. Turn on password sign-in or
          test a provider first.
        </Note>
      )}
      {signIn.providers.length === 0 ? null : (
        <div>
          {signIn.providers.map((provider) => (
            <ProviderRow
              key={provider.id}
              provider={provider}
              origin={origin}
              waiting={waitingProvider === provider.id}
              busy={busy}
              onTest={onTest}
            />
          ))}
        </div>
      )}
    </Panel>
  );
}
