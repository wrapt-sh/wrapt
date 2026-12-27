import { Command, Head, IconBox, Line } from '../../look/parts';
import { Nav } from '../../look/Shell';
import { sleepSentence } from '../words';
import type { ScreenNav } from './types';

export interface ElsewhereScreenProps extends ScreenNav {
  team: boolean;
  here: string;
  /** The desktop app asks: it sets Wrapt up on this computer only, until OV6d. */
  app?: boolean;
  /** "Just me, on this computer" can be chosen here. */
  canSolo?: boolean;
  /** The app: to the place where the address of that Wrapt is typed. */
  onJoin?: () => void;
}

/**
 * "Always on" or "My team" on a Wrapt that answers only on this computer: it is set up on the
 * computer that will run it, not from here (ADR-0130). The only way on is "Just
 * me" on this one.
 */
export function ElsewhereScreen({
  team,
  here,
  app = false,
  canSolo = true,
  onJoin,
  onBack,
  onNext,
}: ElsewhereScreenProps) {
  if (app) {
    return (
      <>
        <Head title="Where Wrapt runs">
          {team
            ? 'A team needs a server everyone can reach.'
            : 'It needs a computer that stays on.'}
        </Head>
        <div className="ob3-panel ob3-callout">
          <IconBox name={team ? 'server' : 'mini'} />
          <div className="flex min-w-0 flex-1 flex-col gap-3">
            <span>
              <b>Set Wrapt up there first</b>
              <span>
                Run this there with a domain name that points to that computer, and open the address
                it prints. Then join it from this app.
              </span>
            </span>
            {/* Without a domain the address is `localhost`, which no other computer can open. */}
            <Command text="wrapt server up --domain wrapt.example.com" />
          </div>
        </div>
        <Line tone="faint">This app cannot set up another computer yet.</Line>
        <Nav
          onBack={onBack}
          onNext={canSolo ? onNext : (onJoin ?? onNext)}
          next={canSolo ? `Just me, on ${here} instead` : 'Join it'}
          skip={canSolo && onJoin !== undefined ? { label: 'Join it', onSkip: onJoin } : null}
        />
      </>
    );
  }
  return (
    <>
      <Head title="Where Wrapt runs">This Wrapt runs on {here}, where you started it.</Head>
      <div className="ob3-panel ob3-callout">
        <IconBox name={team ? 'server' : 'mini'} />
        {team ? (
          <span>
            <b>A team needs a server everyone can reach</b>
            <span>
              Run the server command there, with a domain name that points to it, and open the
              address it prints.
            </span>
          </span>
        ) : (
          <span>
            <b>{sleepSentence(here)}</b>
            <span>To avoid that, set Wrapt up on the always-on computer instead.</span>
          </span>
        )}
      </div>
      <Line
        tone="faint"
        info={`Set Wrapt up on the computer that will run it. Or use this one just for you, on ${here}, and grow later.`}
      >
        Nothing is set up here.
      </Line>
      <Nav onBack={onBack} onNext={onNext} next={`Just me, on ${here} instead`} />
    </>
  );
}
