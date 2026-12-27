import type { SubmitEvent } from 'react';
import { Field, Head, Line } from '../../look/parts';
import { Nav } from '../../look/Shell';
import type { ScreenNav } from './types';

export interface JoinScreenProps extends ScreenNav {
  value: string;
  onChange: (value: string) => void;
  error?: string | null;
  /** The address is being checked (the app). */
  busy?: boolean;
  /** The line under the field, when it is not about the team's own pages. */
  line?: string;
}

export function JoinScreen({
  value,
  onChange,
  error,
  busy = false,
  line = "Opens your team's own pages.",
  onBack,
  onNext,
}: JoinScreenProps) {
  const submit = (event: SubmitEvent) => {
    event.preventDefault();
    onNext();
  };
  return (
    <>
      <Head title="Join your team's Wrapt">
        Paste your invite link or your team&apos;s address.
      </Head>
      <form noValidate className="contents" onSubmit={submit}>
        <div className="ob3-panel ob3-form one">
          <Field
            id="setup-join"
            label="Invite link or address"
            value={value}
            onValue={onChange}
            error={error}
            placeholder="https://"
            data-first-field
          />
        </div>
        <Line
          tone="faint"
          info="An invite link opens your team's own pages; a bare address opens its sign-in."
        >
          {line}
        </Line>
        <Nav onBack={onBack} next="Join" disabled={busy || value.trim() === ''} />
      </form>
    </>
  );
}
