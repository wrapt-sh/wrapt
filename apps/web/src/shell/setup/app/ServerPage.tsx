import { useState } from 'react';
import { Head, Line } from '../look/parts';
import { Nav, Shell } from '../look/Shell';
import { Steps } from '../look/Steps';
import { reasonOf, type AppHost, type ServerState } from './host';
import { AppSettingUp } from './AppSettingUp';
import { failureText, hereOf, updateList, useServer } from './server';
import { serverActions, type Action } from './Trouble';

/**
 * What the app shows while the Wrapt on this computer starts, updates or could not start, after it
 * was set up. The app puts the Wrapt in its place when it answers.
 */
export function ServerPage({ host, failed }: { host: AppHost; failed: boolean }) {
  const [state] = useServer(host, true);
  // Once a backup was announced this start is an update, also after the server answers.
  const [updating, setUpdating] = useState(false);
  if (!updating && state?.progress?.includes('backing_up') === true) setUpdating(true);
  return (
    <Shell screen="server" progress={0.5}>
      {state === null ? null : (
        <Content host={host} state={state} failed={failed} updating={updating} />
      )}
    </Shell>
  );
}

function Content({
  host,
  state,
  failed,
  updating,
}: {
  host: AppHost;
  state: ServerState;
  /** The app opened the failure page: also for a server that never started, or was refused. */
  failed: boolean;
  updating: boolean;
}) {
  // A setup begun in the app: its list, wherever the app opened it.
  if (state.setup !== null) return <AppSettingUp host={host} state={state} />;
  if (state.state === 'failed' || (failed && state.state !== 'starting')) {
    return <Failed host={host} state={state} />;
  }
  if (updating) {
    return (
      <>
        <Head title="Updating Wrapt">Your data is backed up first.</Head>
        <Steps steps={updateList(state)} finished={state.state === 'ready'} solo />
      </>
    );
  }
  return (
    <>
      <Head mark="logo" title={`Opening Wrapt on ${hereOf(state)}`} />
      <Line tone="faint">Only you can reach it.</Line>
    </>
  );
}

function Failed({ host, state }: { host: AppHost; state: ServerState }) {
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const [first, second] = serverActions(host, state);
  const press = (action: Action) => () => {
    setBusy(true);
    setProblem(null);
    action
      .run()
      .catch((error: unknown) => {
        setProblem(reasonOf(error));
      })
      .finally(() => {
        setBusy(false);
      });
  };
  return (
    <>
      <Head mark="warn" title="Wrapt could not start">
        {failureText(state)}
      </Head>
      {problem === null ? null : <Line tone="bad">{problem}</Line>}
      <Nav
        next={first.label}
        disabled={busy}
        onNext={press(first)}
        skip={second === undefined ? null : { label: second.label, onSkip: press(second) }}
      />
    </>
  );
}
