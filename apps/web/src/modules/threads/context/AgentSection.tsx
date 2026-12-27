import { useQuery } from '@tanstack/react-query';
import { optionsQuery } from '../api';
import { agentName } from '../format';
import { AUTONOMY_LABEL, modelSummary, threadPlace } from '../model-controls';
import type { Thread } from '../types';
import { Kv, Section } from './Section';

/**
 * The Info panel's Agent section (mockup `thInfo`): the agent, its model with the effort and fast
 * mode ("Opus 5.5 · High · Fast") and the permission mode. Names come from the options and fall
 * back to the ids until they load. The mockup's Subagents row waits for subagents on the DTO.
 */
export function AgentSection({ thread }: { thread: Thread }) {
  const options = useQuery(optionsQuery()).data;
  const agent =
    options?.agents.find((a) => a.agent === thread.agent)?.label ?? agentName(thread.agent);
  return (
    <Section title="Agent">
      <Kv
        rows={[
          ['Agent', agent],
          [
            'Model',
            modelSummary(
              options,
              thread.agent,
              thread.model,
              thread.effort,
              thread.fast,
              threadPlace(thread),
            ),
          ],
          ['Permissions', AUTONOMY_LABEL[thread.autonomy]],
        ]}
      />
    </Section>
  );
}
