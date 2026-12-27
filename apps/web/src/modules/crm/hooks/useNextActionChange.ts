import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { useCallback, useRef, useState } from 'react';
import { notify } from '@/shell/sdk';
import { completeNextAction, invalidateCrm, setNextAction } from '../api';
import type { NextActionChoice } from '../components/pickers';
import type { Deal } from '../types';

/**
 * Applies the pick of the shared next-action picker to a deal: a kind and a day set the action
 * (the same task moves its date), "done" completes the open one. The company and the deal are read
 * again after it; a failure is told in a notification, as the board's context menu does.
 *
 * One change runs at a time (`pending`; a pick while one is in flight is ignored), so two quick
 * picks cannot create two tasks. A retry of the same pick after a failure keeps its request id, so
 * the server treats it as the same request; a new pick, or a success, starts a new one.
 */
export function useNextActionChange(deal: Deal | undefined, companyName: string) {
  const [pending, setPending] = useState(false);
  const busy = useRef(false);
  const request = useRef<{ pick: string; id: string } | null>(null);
  const apply = useCallback(
    (choice: NextActionChoice | 'done'): void => {
      if (!deal || busy.current) return;
      busy.current = true;
      setPending(true);
      let run: Promise<unknown>;
      if (choice === 'done') {
        run = deal.next_action
          ? completeNextAction(deal.next_action.task_key, deal.key)
          : Promise.resolve();
      } else {
        const pick = `${deal.key}|${choice.kind}|${choice.due}`;
        if (request.current?.pick !== pick) request.current = { pick, id: newIdempotencyKey() };
        run = setNextAction(deal.key, {
          kind: choice.kind,
          due: choice.due,
          request_id: request.current.id,
        });
      }
      void Promise.resolve(run)
        .then(() => {
          request.current = null;
          return invalidateCrm([deal.key, deal.company.key]);
        })
        .catch((error: unknown) => {
          notify({
            title: `Could not change the next action of ${companyName}`,
            description: toApiError(error).message,
          });
        })
        .finally(() => {
          busy.current = false;
          setPending(false);
        });
    },
    [deal, companyName],
  );
  return { apply, pending };
}
