import type { SubmitEvent } from 'react';
import { Field, Head } from '../../look/parts';
import { Nav } from '../../look/Shell';
import type { ScreenNav } from './types';

export interface CodeScreenProps extends ScreenNav {
  value: string;
  onChange: (value: string) => void;
  error?: string | null;
  busy?: boolean;
}

export function CodeScreen({
  value,
  onChange,
  error,
  busy = false,
  onBack,
  onNext,
  dots,
}: CodeScreenProps) {
  const submit = (event: SubmitEvent) => {
    event.preventDefault();
    if (!busy) onNext();
  };
  return (
    <>
      <Head title="Enter the setup code">
        The install command printed it. Paste the code or the whole link.
      </Head>
      <form noValidate className="contents" onSubmit={submit}>
        <div className="ob3-panel ob3-form one">
          <Field
            id="setup-code"
            label="Setup code"
            mono
            value={value}
            onValue={onChange}
            placeholder="wsetup_..."
            hint="It works once, for 24 hours."
            error={error}
            data-first-field
          />
        </div>
        <Nav onBack={onBack} disabled={busy || value.trim() === ''} dots={dots} />
      </form>
    </>
  );
}
