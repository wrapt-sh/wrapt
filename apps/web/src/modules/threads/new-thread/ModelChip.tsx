import { Icon, Popover, PopoverContent, PopoverTrigger, cn } from '@wrapt/ui';
import { ChevronDown } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { defaultAgentFor, effectiveEffort, modelLabel, modelOptionOf } from '../model-controls';
import { draftAgent, draftModel, draftPlace, draftUnavailable, type DraftProps } from './draft';
import { ModelFace, ModelPopoverBody, SELECT_MODEL } from './ModelPopover';
import { MODEL_COLLISION, MODEL_POP, TOOL_CHIP, WIDTH, WithError } from './popover-parts';
import { useOpencodeCheck } from './use-opencode-check';

/**
 * The model chip of the tool row (mockup `modelPop`): the agent's mark, the model's name, the
 * reasoning effort and a bolt when fast. The popover has one tab per agent, the models of the
 * place the thread runs (this computer's own list on *Worktree*), the model's efforts and its fast
 * switch. Picking a model or an effort sets the agent too (plan, Revision 4); a model without fast
 * clears fast, one without the chosen effort clears the effort, and one without plan mode (Codex)
 * turns *Plan first* off. When the draft's agent cannot be used where it runs (OS5b-1), the chip
 * reads *Select model*. On this computer OpenCode is asked again what it has each time the menu
 * opens, and when it is the draft's agent or the person can use no agent yet: its local models need
 * no account (OS5d-1 D2).
 */
export function ModelChip({
  draft,
  change,
  options,
  project,
  error,
  side,
  popupClassName,
}: DraftProps): ReactNode {
  const [open, setOpen] = useState(false);
  const place = draftPlace(draft, options, project);
  const agent = draftAgent(draft, options, project);
  const agentOption = options.agents.find((a) => a.agent === agent);
  const model = draftModel(draft, options, project);
  const option = modelOptionOf(options, agent, model, place);
  const effort =
    draft.effort !== undefined && (option?.efforts ?? []).includes(draft.effort)
      ? draft.effort
      : undefined;
  const fast = draft.fast === true && option?.fast === true && draft.autonomy !== 'auto';
  const unusable = draftUnavailable(draft, options, project) !== null;
  const here = place === 'host';
  const checking = here && (agent === 'opencode' || unusable);
  const check = useOpencodeCheck(checking || (here && open));
  // Opening turns the check on; when it is on already, opening asks again.
  const openMenu = (next: boolean) => {
    if (next && checking) check.again();
    setOpen(next);
  };
  const gone = draft.agent === agent && draft.model !== undefined && draft.model !== model;
  return (
    <WithError error={error}>
      <Popover open={open} onOpenChange={openMenu}>
        <PopoverTrigger className={TOOL_CHIP} title="Agent, model and reasoning">
          {unusable ? (
            <span>{SELECT_MODEL}</span>
          ) : (
            <ModelFace
              agent={agent}
              agentLabel={agentOption?.label ?? agent}
              label={modelLabel(options, agent, model, place)}
              effort={effectiveEffort(option, effort)}
              fast={fast}
            />
          )}
          <Icon icon={ChevronDown} size={13} className="text-fg-3" />
        </PopoverTrigger>
        <PopoverContent
          side={side ?? 'top'}
          align="start"
          aria-label="Agent, model and reasoning"
          collisionAvoidance={MODEL_COLLISION}
          className={cn(WIDTH.model, MODEL_POP, popupClassName)}
        >
          <ModelPopoverBody
            options={options}
            selected={{ agent, model, effort, fast }}
            place={place}
            defaultAgent={defaultAgentFor(options, place)}
            autoOn={draft.autonomy === 'auto'}
            check={here ? check : undefined}
            gone={gone ? draft.model : undefined}
            onModel={(a, id) => {
              const next = modelOptionOf(options, a, id, place);
              change({
                agent: a,
                model: id,
                effort:
                  draft.effort !== undefined && (next?.efforts ?? []).includes(draft.effort)
                    ? draft.effort
                    : undefined,
                fast: next?.fast === true ? draft.fast : undefined,
                plan: next?.plan_mode === true ? draft.plan : undefined,
              });
              setOpen(false);
            }}
            onEffort={(a, id, e) => {
              const next = modelOptionOf(options, a, id, place);
              change({
                agent: a,
                model: id,
                effort: e ?? undefined,
                fast: next?.fast === true && a === agent ? draft.fast : undefined,
                plan: next?.plan_mode === true && a === agent ? draft.plan : undefined,
              });
            }}
            onFast={(a, id, on) => {
              const next = modelOptionOf(options, a, id, place);
              change({
                agent: a,
                model: id,
                effort: a === agent && draft.effort !== undefined ? draft.effort : undefined,
                fast: on && next?.fast === true,
                plan: next?.plan_mode === true && a === agent ? draft.plan : undefined,
              });
            }}
          />
        </PopoverContent>
      </Popover>
    </WithError>
  );
}
