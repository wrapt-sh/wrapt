import { useState } from 'react';
import { Head, Line } from '../look/parts';
import { Nav } from '../look/Shell';
import { Steps } from '../look/Steps';
import { reasonOf, type AppHost, type ServerState } from './host';
import { failureText, hereOf, setupList } from './server';
import { serverActions, Trouble } from './Trouble';

/**
 * "Setting up Wrapt on this Mac" in the app: the browser's list, with the start of the server as
 * its first two steps. The new Wrapt's own page does the rest, hidden, and the app passes on what
 * it reports (ADR-0130 section 3).
 */
export function AppSettingUp({ host, state }: { host: AppHost; state: ServerState }) {
  const [problem, setProblem] = useState<string | null>(null);
  const [opening, setOpening] = useState(false);
  const here = hereOf(state);
  const steps = setupList(state);
  const finished = state.setup?.finished === true;
  const failed = state.setup?.steps.find((step) => step.state === 'failed');
  const trouble =
    state.state === 'failed' ? (
      <Trouble text={failureText(state)} actions={serverActions(host, state)} />
    ) : failed === undefined ? null : (
      <Trouble
        key={`${failed.id} ${failed.reason ?? ''}`}
        text={failed.reason ?? 'This step did not finish.'}
        actions={[
          { label: 'Try again', run: () => host.decide('retry') },
          failed.optional
            ? { label: 'Continue without it', run: () => host.decide('skip') }
            : { label: 'Show the log folder', run: () => host.openOutside('logs') },
        ]}
      />
    );
  return (
    <>
      {finished ? (
        <Head mark="check" title={`Wrapt is set up on ${here}`}>
          {steps.some((step) => step.state === 'skipped')
            ? 'What you left out is in Admin, for later.'
            : 'Everything you chose is in place.'}
        </Head>
      ) : (
        <Head
          {...(trouble === null ? {} : { mark: 'warn' as const })}
          title={`Setting up Wrapt on ${here}`}
        >
          This takes about a minute the first time.
        </Head>
      )}
      <Steps steps={steps} finished={finished} solo trouble={trouble} />
      {problem === null ? null : <Line tone="bad">{problem}</Line>}
      {finished ? (
        <Nav
          disabled={opening}
          onNext={() => {
            setOpening(true);
            setProblem(null);
            host.openSetUp().catch((error: unknown) => {
              setOpening(false);
              setProblem(reasonOf(error));
            });
          }}
        />
      ) : null}
    </>
  );
}
