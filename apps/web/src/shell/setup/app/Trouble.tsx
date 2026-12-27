import { useState, type ReactNode } from 'react';
import { Problem, Soft } from '../look/parts';
import { reasonOf, type AppHost, type ServerState } from './host';

export interface Action {
  label: string;
  run: () => Promise<void>;
}

/** What went wrong and what the person can do, under the step of the list that failed. */
export function Trouble({ text, actions }: { text: ReactNode; actions: readonly Action[] }) {
  const [busy, setBusy] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const press = async (run: Action['run']) => {
    setBusy(true);
    setProblem(null);
    try {
      await run();
    } catch (error) {
      setProblem(reasonOf(error));
    }
    setBusy(false);
  };
  return (
    <div className="ob3-do">
      <p className="ob3-nowd" role="alert">
        {text}
      </p>
      {problem === null ? null : <Problem>{problem}</Problem>}
      <div className="ob3-btns">
        {actions.map(({ label, run }, i) => (
          <Soft
            key={label}
            strong={i === 0}
            disabled={busy}
            onClick={() => {
              void press(run);
            }}
          >
            {label}
          </Soft>
        ))}
      </div>
    </div>
  );
}

/** What helps when the server did not start; the first one is the way on. */
export function serverActions(host: AppHost, state: ServerState): [Action, ...Action[]] {
  const open = (what: Parameters<AppHost['openOutside']>[0]) => () => host.openOutside(what);
  // It answers when the server is up or has failed again; the page follows the state meanwhile.
  const again: Action = { label: 'Try again', run: () => host.retryServer() };
  switch (state.code) {
    case 'postgres_missing':
    case 'postgres_wrong_version':
      return [
        {
          label: state.computer === 'mac' ? 'Get Postgres.app' : 'Get PostgreSQL',
          run: open('postgres_download'),
        },
        again,
      ];
    case 'port_in_use':
      return [again];
    case 'already_running':
      return [{ label: 'Open in browser', run: open('in_browser') }, again];
    default:
      return [again, { label: 'Show the log folder', run: open('logs') }];
  }
}
