import type { LaunchModeSpec } from '@/shell/sdk/manifest';
import { AskControls } from './AskControls';
import { useAskAvailability } from './availability';

export { useAskAvailability };

/** The shell's own launch mode id (reserved in the registry). */
export const ASK_MODE_ID = 'ask';

const askAlone = (things: string) =>
  `Ask anything about the company. Type [[ to bring in ${things}.`;
const askOrStart = (things: string) =>
  `Ask anything about the company, or give an agent a job. Type [[ to bring in ${things}.`;
const ASK_FOLLOW_UP = 'Ask a follow-up';

/**
 * The box's placeholder in Ask mode (mockup `lpBox`): "Ask a follow-up" while an answer is shown,
 * else the long sentence when *Start a thread* is offered beside Ask and the short one when not.
 */
export function askPlaceholder({
  followUp,
  others,
  things,
}: {
  followUp: boolean;
  others: boolean;
  things: string;
}) {
  if (followUp) return ASK_FOLLOW_UP;
  return others ? askOrStart(things) : askAlone(things);
}

/**
 * The shell's Ask mode of Home's box (plan E1, E15, HL6; ADR-0129): priority 1, so it is the
 * default where it is offered. The shell registers it itself; no module can claim `ask`.
 */
export const ASK_MODE: LaunchModeSpec = {
  id: ASK_MODE_ID,
  label: 'Ask',
  priority: 1,
  inputLabel: 'Ask a question',
  placeholder: askAlone,
  useAvailability: useAskAvailability,
  Controls: AskControls,
};
