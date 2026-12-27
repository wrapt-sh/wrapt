import { Icon, Popover, PopoverContent, PopoverTrigger } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { ChevronDown } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { optionsQuery } from '../api';
import { useThreadActions } from '../hooks/use-thread-actions';
import {
  GUEST_OUTDATED,
  NO_LONGER_LISTED,
  catalogOf,
  effectiveEffort,
  modelLabel,
  modelOptionOf,
  threadPlace,
} from '../model-controls';
import { ModelFace, ModelPopoverBody } from '../new-thread/ModelPopover';
import { MODEL_COLLISION, MODEL_POP, TOOL_CHIP, WIDTH } from '../new-thread/popover-parts';
import { canManage } from '../permissions';
import type { Thread } from '../types';

/**
 * The model chip of a running thread's composer (mockup `modelChip('follow')`, THR-FR-21): the
 * thread's agent, model, reasoning effort and fast mode. The owner and administrators change the
 * model, effort and fast mode through `PATCH /threads/{key}`, applied from the next message; the
 * agent is fixed. Everyone else, a loop run and an ended thread show the label alone.
 *
 * It lists the catalog of the place the thread runs (this computer's own list for a thread on the
 * host runner) and ignores what the viewer could start (OS5b-1): managing a thread is
 * not starting one. A model its agent no longer lists says so and keeps limited controls.
 */
export function FollowModelChip({ thread }: { thread: Thread }): ReactNode {
  const viewer = useCurrentUser();
  const query = useQuery(optionsQuery());
  const { setModel } = useThreadActions(thread);
  const [open, setOpen] = useState(false);
  const options = query.data;
  const place = threadPlace(thread);
  const option = modelOptionOf(options, thread.agent, thread.model, place);
  // Only once the options name the agent's models can a model be "no longer listed".
  const gone = catalogOf(options, thread.agent, place) !== undefined && option === undefined;
  const face = (
    <ModelFace
      agent={thread.agent}
      agentLabel={options?.agents.find((a) => a.agent === thread.agent)?.label ?? thread.agent}
      label={modelLabel(options, thread.agent, thread.model, place)}
      effort={effectiveEffort(option, thread.effort)}
      fast={thread.fast === true}
      note={gone ? NO_LONGER_LISTED : undefined}
    />
  );
  // The server refuses a model change on a loop run and on an ended thread (`409`).
  const fixed =
    thread.kind === 'loop_run' || thread.status === 'failed' || thread.status === 'done';
  if (!canManage(thread, viewer) || fixed || !options)
    return (
      <span className={`${TOOL_CHIP} text-fg-2`} title="Agent, model and reasoning">
        {face}
      </span>
    );
  const outdated = thread.model_controls === false;
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger className={TOOL_CHIP} title="Agent, model and reasoning">
        {face}
        <Icon icon={ChevronDown} size={13} className="text-fg-3" />
      </PopoverTrigger>
      <PopoverContent
        side="top"
        align="start"
        aria-label="Agent, model and reasoning"
        collisionAvoidance={MODEL_COLLISION}
        className={`${WIDTH.model} ${MODEL_POP}`}
      >
        <ModelPopoverBody
          options={options}
          selected={{
            agent: thread.agent,
            model: thread.model,
            effort: thread.effort ?? undefined,
            fast: thread.fast === true,
          }}
          place={place}
          lockedAgent={thread.agent}
          locked={outdated ? GUEST_OUTDATED : undefined}
          autoOn={thread.autonomy === 'auto'}
          foot="A new model applies from the next message."
          onModel={(_agent, id) => {
            // The server keeps the effort, and turns fast mode off for a model without it. An
            // effort the new model does not offer goes back to the model's default with it, or the
            // server would refuse the change (PR review M1; mockup `modelPop`).
            if (id !== thread.model) {
              const next = modelOptionOf(options, thread.agent, id, place);
              const keeps = thread.effort == null || (next?.efforts ?? []).includes(thread.effort);
              setModel(keeps ? { model: id } : { model: id, effort: null });
            }
            setOpen(false);
          }}
          onEffort={(_agent, _id, effort) => {
            setModel({ effort });
          }}
          onFast={(_agent, _id, on) => {
            setModel({ fast: on });
          }}
        />
      </PopoverContent>
    </Popover>
  );
}
