import { parseQueryKey } from '@wrapt/api-client/query';
import { buttonVariants } from '@wrapt/ui';
import { useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { EntityChip } from '@/shell/sdk';

/*
 * The Inbox renderers of the six `ab.*` item types (DT10a, `inbox.rs`). The shell draws the
 * severity bar and the title and mounts a renderer, handing it only the item id, under the title
 * in place of its default meta line. So the renderer reads the item from the shell's Inbox lists
 * in the query cache, as Loops' and Threads' renderers do: the subject chip, a line of what to do
 * and a link to the page where it is done.
 */

interface InboxItemLike {
  id: string;
  subject_ref?: string | null;
}

const itemsOf = (data: unknown): InboxItemLike[] => {
  if (typeof data !== 'object' || data === null) return [];
  const record = data as { items?: unknown; pages?: unknown };
  if (Array.isArray(record.items)) return record.items as InboxItemLike[];
  if (Array.isArray(record.pages)) return record.pages.flatMap(itemsOf);
  return [];
};

/** The item with this id from any Inbox list the shell holds (the Inbox grid or a Home panel). */
function useInboxItem(id: string): InboxItemLike | undefined {
  const queryClient = useQueryClient();
  for (const query of queryClient.getQueryCache().findAll({
    predicate: (q) => {
      const key = parseQueryKey(q.queryKey);
      return key?.module === 'shell' && key.kind === 'list' && key.collection === 'inbox';
    },
  })) {
    const found = itemsOf(query.state.data).find((item) => item.id === id);
    if (found) return found;
  }
  return undefined;
}

function AbItem({ id, text, action }: { id: string; text: string; action: string }) {
  const item = useInboxItem(id);
  const ref = item?.subject_ref;
  if (!ref) return null;
  const flag = ref.startsWith('FF-');
  const stop = (event: { stopPropagation: () => void }): void => {
    event.stopPropagation();
  };
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2 text-sm text-fg-2">
      <EntityChip refId={ref} />
      <span>{text}</span>
      {flag ? (
        <Link
          to="/ab/flags/$ref"
          params={{ ref }}
          className={buttonVariants({ size: 'sm' })}
          onClick={stop}
        >
          {action}
        </Link>
      ) : (
        <Link
          to="/ab/$ref"
          params={{ ref }}
          className={buttonVariants({ size: 'sm' })}
          onClick={stop}
        >
          {action}
        </Link>
      )}
    </div>
  );
}

/** `ab.review_requested`: a draft waits for a reviewer. */
export const ReviewRequested = ({ id }: { id: string }) => (
  <AbItem id={id} text="Waiting for your review" action="Review test" />
);

/** `ab.srm_alert`: the arms are not splitting as planned. */
export const SrmAlert = ({ id }: { id: string }) => (
  <AbItem
    id={id}
    text="Sample ratio mismatch: the arms are not splitting as planned"
    action="Open test"
  />
);

/** `ab.guardrail_alert`: a guardrail moved against the plan. */
export const GuardrailAlert = ({ id }: { id: string }) => (
  <AbItem id={id} text="A guardrail moved against the plan" action="Open test" />
);

/** `ab.exposure_gap`: no exposures for 24 hours. */
export const ExposureGap = ({ id }: { id: string }) => (
  <AbItem id={id} text="No exposures for 24 hours: check the flag and the SDK" action="Open test" />
);

/** `ab.decision_due`: the end date or the planned sample was reached. */
export const DecisionDue = ({ id }: { id: string }) => (
  <AbItem id={id} text="Ready for a decision, an extension or a new plan" action="Decide" />
);

/** `ab.flag_stale`: a flag nobody has changed for 30 days or one that serves everyone. */
export const FlagStale = ({ id }: { id: string }) => (
  <AbItem id={id} text="Stale flag: remove it once nothing reads it" action="Open flag" />
);
