import { moduleCodeOf } from '../api';
import { ERROR_MESSAGE } from '../model';
import { actionErrorText } from './action-error';

/**
 * The words of a refused readout call. The agent refusal and the not-ready window have their own
 * lines (the generic 403 line of `actionErrorText` would hide the first); everything else (a
 * guard, a viewer without the right, the server's message) goes through `actionErrorText`.
 */
export function readoutErrorText(error: unknown): string {
  const code = moduleCodeOf(error);
  if (code === 'campaigns.agent_unsupported' || code === 'campaigns.window_not_ready')
    return ERROR_MESSAGE[code] ?? actionErrorText(error);
  return actionErrorText(error);
}

/** Agents cannot take, waive or close (CM3a): the screen hides those controls for an agent user. */
export const isAgentUser = (user: object): boolean => 'kind' in user && user.kind === 'agent';
