import { Pictures } from '../../look/choices';
import { Head, Line } from '../../look/parts';
import { Nav } from '../../look/Shell';
import type { ScreenNav } from './types';

export type StartPath = 'new' | 'join';

export interface StartScreenProps extends ScreenNav {
  path: StartPath | null;
  onPath: (path: StartPath) => void;
  /** A Wrapt runs on this computer already (the app): the first card opens it. */
  open?: { here: string } | undefined;
  /** A quiet link below: "Bring Wrapt back from a server", or the app's runner page. */
  link?: { label: string; onSkip: () => void } | undefined;
  /** Why the chosen card did not open. */
  problem?: string | null;
}

export function StartScreen({
  path,
  onPath,
  open,
  link,
  problem = null,
  onNext,
  dots,
}: StartScreenProps) {
  return (
    <>
      <Head mark="logo" title="Welcome to Wrapt">
        {open === undefined
          ? "Set up a new Wrapt, or join your team's."
          : "Open your Wrapt, or join your team's."}
      </Head>
      <div className="ob3-panel fit">
        <Pictures
          label="What do you want to do?"
          value={path}
          onChange={onPath}
          options={[
            {
              value: 'new',
              title: open === undefined ? 'Set up a new Wrapt' : `Open Wrapt on ${open.here}`,
              line: open === undefined ? 'For you or your team' : 'Your data stays here',
              art: 'new',
            },
            {
              value: 'join',
              title: "Join your team's Wrapt",
              line: 'With an invite link',
              art: 'join',
            },
          ]}
        />
      </div>
      {problem === null ? null : <Line tone="bad">{problem}</Line>}
      <Nav
        onNext={onNext}
        disabled={path === null}
        dots={dots}
        next={open !== undefined && path === 'new' ? 'Open' : 'Continue'}
        skip={link ?? null}
      />
    </>
  );
}
