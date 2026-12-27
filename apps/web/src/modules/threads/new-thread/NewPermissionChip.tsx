import { Icon, Popover, PopoverContent, PopoverTrigger, cn } from '@wrapt/ui';
import { Check, ChevronDown } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { DEFAULT_MODE, MODES, modeAvailability } from '../chat/PermissionChip';
import { modelOptionOf } from '../model-controls';
import { draftAgent, draftModel, draftPlace, type DraftProps } from './draft';
import { Faint, META_CHIP, POP, PopFoot, PopHead, WIDTH, WithError } from './popover-parts';

/**
 * The permission chip of the new-thread composer (mockup `permChip('new')`): the autonomy the
 * thread starts with. A mode the draft's agent lacks is listed disabled with the agents that have
 * it; the popover is right-aligned.
 */
export function NewPermissionChip({
  draft,
  change,
  options,
  project,
  error,
  side,
  popupClassName,
}: DraftProps): ReactNode {
  const [open, setOpen] = useState(false);
  const agentId = draftAgent(draft, options, project);
  const agent = options.agents.find((a) => a.agent === agentId);
  const supports = (mode: string): boolean =>
    agent ? agent.autonomy.some((a) => a === mode) : true;
  const supporters = (mode: string): string[] =>
    options.agents.filter((a) => a.autonomy.some((m) => m === mode)).map((a) => a.label);
  // A mode the agent lacks never shows as chosen: the body leaves it out (`createBody`).
  const wanted = draft.autonomy ?? DEFAULT_MODE;
  const current = supports(wanted) ? wanted : DEFAULT_MODE;
  const fastOn =
    draft.fast === true &&
    modelOptionOf(
      options,
      agentId,
      draftModel(draft, options, project),
      draftPlace(draft, options, project),
    )?.fast === true;
  const label = MODES.find((m) => m.id === current)?.label ?? current;
  return (
    <WithError error={error}>
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger
          className={`${META_CHIP} [&>span]:font-medium [&>span]:text-fg`}
          title="Permission mode"
        >
          <span>{label}</span>
          <Icon icon={ChevronDown} size={13} className="text-fg-3" />
        </PopoverTrigger>
        <PopoverContent
          side={side ?? 'top'}
          align="end"
          aria-label="Permission mode"
          className={cn(WIDTH.perm, POP, popupClassName)}
        >
          <PopHead>Permissions</PopHead>
          {MODES.map((mode) => {
            const { ok, note, hint } = modeAvailability(mode, {
              supports: supports(mode.id),
              supporters: supporters(mode.id),
              fast: fastOn,
            });
            return (
              <button
                key={mode.id}
                type="button"
                disabled={!ok}
                className="flex items-start gap-2 rounded-sm px-2.25 py-1.5 text-left outline-none hover:bg-hover focus-visible:bg-hover disabled:cursor-default disabled:opacity-50 disabled:hover:bg-transparent"
                onClick={() => {
                  change({ autonomy: mode.id });
                  setOpen(false);
                }}
              >
                <span className="flex min-w-0 flex-1 flex-col gap-px">
                  <span className="text-md">
                    {mode.label}
                    {mode.id === DEFAULT_MODE ? (
                      <>
                        {' '}
                        <Faint>Default</Faint>
                      </>
                    ) : null}
                    {note === null ? null : (
                      <>
                        {' '}
                        <Faint>· {note}</Faint>
                      </>
                    )}
                  </span>
                  <span className="text-sm text-fg-3">{hint}</span>
                </span>
                {mode.id === current ? <Icon icon={Check} size={14} /> : null}
              </button>
            );
          })}
          <PopFoot>
            Effects outside the machine are always checked: review policies and protected branches.
          </PopFoot>
        </PopoverContent>
      </Popover>
    </WithError>
  );
}
