import { CardChoices } from '../../look/choices';
import { Head, IconBox, Line, Pill } from '../../look/parts';
import { Nav } from '../../look/Shell';
import { foldersSentence } from '../words';
import type { ScreenNav } from './types';

/**
 * "Where should agents work?" for a setup on this computer that was interrupted before anybody
 * saw the sentence about folders: Continue beside it is the acknowledgement (plan D3).
 */
export function AgentsScreen({ here, onBack, onNext, dots }: ScreenNav & { here: string }) {
  return (
    <>
      <Head title="Where should agents work?">Agents run your threads. Pick where they work.</Head>
      <div className="ob3-panel fit">
        <CardChoices
          label="Where should agents work?"
          value="folders"
          onChange={() => undefined}
          options={[
            {
              value: 'folders',
              title: `In folders on ${here}`,
              line: 'Fastest. Agents work as you.',
              icon: <IconBox name="folder" />,
              pill: <Pill tone="rec">Recommended</Pill>,
            },
          ]}
        />
      </div>
      <Line>{foldersSentence(here)}</Line>
      <Line tone="faint">Add more computers any time, in Admin › Runners.</Line>
      <Nav onBack={onBack} onNext={onNext} dots={dots} />
    </>
  );
}
