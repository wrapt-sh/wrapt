import { Pictures } from '../../look/choices';
import { Head, Line } from '../../look/parts';
import { Nav } from '../../look/Shell';
import type { Use } from '../plan';
import { foldersSentence } from '../words';
import type { ScreenNav } from './types';

export interface UseScreenProps extends ScreenNav {
  use: Use | null;
  onUse: (use: Use) => void;
  /** This browser runs on the computer Wrapt runs on, or this is the app. */
  canSolo: boolean;
  /** Why "Just me, on this computer" is off, when it is not for a browser on another one. */
  soloOff?: { badge: string; line: string };
  /** "this Mac". */
  here: string;
}

/**
 * "How will you use Wrapt?". With "Just me" chosen, the sentence about agents in folders stands
 * beside Continue, so pressing it acknowledges them (ADR-0123, "OV3b amendment").
 */
export function UseScreen({
  use,
  onUse,
  canSolo,
  soloOff = { badge: 'Needs this computer', line: 'Open Wrapt on that computer to choose it' },
  here,
  onBack,
  onNext,
  dots,
}: UseScreenProps) {
  return (
    <>
      <Head title="How will you use Wrapt?">You can grow later. Nothing is lost.</Head>
      <div className="ob3-panel fit">
        <Pictures
          label="How will you use Wrapt?"
          value={use}
          onChange={onUse}
          options={[
            {
              value: 'solo',
              title: `Just me, on ${here}`,
              line: canSolo ? `While ${here} sleeps, agents pause` : soloOff.line,
              art: 'laptop',
              badge: canSolo ? 'Simplest' : soloOff.badge,
              disabled: !canSolo,
            },
            {
              value: 'always',
              title: 'Just me, always on',
              line: 'Agents work while your laptop sleeps',
              art: 'duo',
            },
            {
              value: 'team',
              title: 'My team',
              line: 'One Wrapt everyone signs in to',
              art: 'people',
            },
          ]}
        />
      </div>
      {use === 'solo' ? (
        <Line info={`Wrapt and your agents run on ${here}. No account, no email.`}>
          {foldersSentence(here)}
        </Line>
      ) : use === 'always' ? (
        <Line
          tone="faint"
          info="Wrapt runs on an always-on computer: a Mac mini, a home server or a cloud server. Reach it from your laptop, a browser or your phone."
        >
          Needs an always-on computer.
        </Line>
      ) : use === 'team' ? (
        <Line
          tone="faint"
          info="Wrapt runs on a server everyone can reach, with invites, sign-in and shared AI accounts."
        >
          Needs a server.
        </Line>
      ) : null}
      <Nav onBack={onBack} onNext={onNext} disabled={use === null} dots={dots} />
    </>
  );
}
