import { toApiError } from '@wrapt/api-client/query';
import { useQueryClient } from '@tanstack/react-query';
import { invalidateQueries, notify, useProjectSlug } from '@/shell/sdk';
import { RULE_SETTINGS, recorderQuery, saveRule } from '../requests';
import type { RecorderRules, RecorderStatus } from '../types';

/**
 * Saving the Recorder's rules (admins). Optimistic: the screen shows the new value at once, each
 * changed rule is written to its admin setting, and a failure puts the previous status back and
 * says so in a toast. The status is read again afterwards, so the screen shows what is stored.
 */
export function useRuleWrites() {
  const queryClient = useQueryClient();
  const project = useProjectSlug();
  return async function save(patch: Partial<RecorderRules>): Promise<boolean> {
    const queryKey = recorderQuery(project).queryKey;
    const previous = queryClient.getQueryData<RecorderStatus>(queryKey);
    queryClient.setQueryData<RecorderStatus>(queryKey, (old) =>
      old ? { ...old, rules: { ...old.rules, ...patch } } : old,
    );
    try {
      for (const field of Object.keys(patch) as (keyof RecorderRules)[])
        await saveRule(RULE_SETTINGS[field], patch[field]);
      return true;
    } catch (error) {
      queryClient.setQueryData(queryKey, previous);
      const detail = toApiError(error).problem?.detail;
      notify({
        title: 'Could not save the rule',
        description: typeof detail === 'string' ? detail : 'Try again in a moment.',
      });
      return false;
    } finally {
      await invalidateQueries({ queryKey });
    }
  };
}
