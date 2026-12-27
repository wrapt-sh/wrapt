import { Button } from '@wrapt/ui';
import { useState } from 'react';
import { WriteGate } from '@/shell/states/WriteGate';
import type { MoveAwaiting } from './api';
import type { FlowContext } from './flow';
import { Steps, TextField, WaitBar } from './parts';
import { REVERSE_EXPIRED, useAwaitComputer } from './queries';
import { Note, Panel } from './ui';

/**
 * The way back on a server (mockup `mvsBack`): the three instructions, the code the computer
 * shows, and Wait for the computer.
 */
export function ToComputerForm({ ctx, onBack }: { ctx: FlowContext; onBack: () => void }) {
  const [code, setCode] = useState('');
  const wait = useAwaitComputer();
  return (
    <Panel title="Move this Wrapt to a computer" hint="The computer opens the connection">
      <ol className="m-0 flex list-decimal flex-col gap-1.5 pl-5 text-md">
        <li>
          On the computer, install Wrapt and choose <b>Bring Wrapt back from a server</b>.
        </li>
        <li>Type this server’s address there.</li>
        <li>Paste the code the computer shows.</li>
      </ol>
      <TextField
        label="Code from the computer"
        value={code}
        placeholder="wsetup_…"
        onChange={setCode}
      />
      <div className="flex flex-wrap items-center gap-2">
        <Button onClick={onBack}>Back</Button>
        <WriteGate>
          {(disabled) => (
            <Button
              variant="primary"
              disabled={disabled || wait.isPending || ctx.busy || code.trim() === ''}
              onClick={() => {
                wait.mutate(code.trim(), {
                  onSuccess: ctx.ok,
                  onError: ctx.fail('wait for the computer'),
                });
              }}
            >
              Wait for the computer
            </Button>
          )}
        </WriteGate>
      </div>
    </Panel>
  );
}

/** "Waiting for the computer to connect…" (up to 15 minutes), the page reading the move meanwhile. */
export function ToComputerWait() {
  return (
    <Panel title="To a computer" hint="Waiting for the computer">
      <Steps
        steps={[
          {
            id: 'code',
            state: 'done',
            title: 'Code received',
            text: 'Wrapt holds it for 15 minutes.',
          },
          {
            id: 'connect',
            state: 'now',
            title: 'Waiting for the computer to connect…',
            text: 'Up to 15 minutes. The computer opens the connection to this server; leave its page open.',
            extra: <WaitBar />,
          },
        ]}
      />
    </Panel>
  );
}

/** The wait ended without the computer: its words and Try again. */
export function ToComputerEnded({
  awaiting,
  onRetry,
}: {
  awaiting: MoveAwaiting;
  onRetry: () => void;
}) {
  const sentence = awaiting.state === 'expired' ? REVERSE_EXPIRED : null;
  return (
    <Panel title="To a computer" hint="The wait ended">
      <Note tone="bad">
        {sentence ??
          (awaiting.error != null && awaiting.error !== ''
            ? awaiting.error
            : 'The computer did not connect.')}
      </Note>
      <div>
        <Button variant="primary" onClick={onRetry}>
          Try again
        </Button>
      </div>
    </Panel>
  );
}
