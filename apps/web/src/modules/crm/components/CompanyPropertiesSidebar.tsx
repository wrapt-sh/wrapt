import { Button, Icon, Input, Popover, PopoverContent, PopoverTrigger } from '@wrapt/ui';
import { CalendarClock, Globe, Info, User } from 'lucide-react';
import { useId, useRef, useState, type ReactElement, type ReactNode } from 'react';
import {
  PersonAvatar,
  usePerson,
  usePluginEnabled,
  useShortcut,
  type ShortcutBinding,
} from '@/shell/sdk';
import { useCompanyPatch } from '../api';
import { fmtDay, isOverdue } from '../format';
import { useDealTransition } from '../hooks/useDealTransition';
import { useFocusIntent } from '../hooks/useFocusIntent';
import { useNextActionChange } from '../hooks/useNextActionChange';
import { DEAL_SHORTCUTS } from '../model/deal-shortcuts';
import type { Company, Deal, DealSummary, NextActionKind, Pipeline } from '../types';
import { ClosePrompt, selectedOf } from './DealState';
import { DealPropertyPopover } from './pickers';
import { NamedChip } from './NamedChip';
import { ProvenanceMarker } from './ProvenanceMarker';
import { StageGlyph } from './StageGlyph';

type Property = 'Stage' | 'Owner' | 'NextAction' | 'Website';

const KIND_LABEL: Record<NextActionKind, string> = { follow_up: 'Follow-up', meeting: 'Meeting' };

const ROW =
  'group relative flex min-h-7 items-center gap-2 rounded-md px-2 text-md hover:bg-hover focus-within:bg-hover';
const STATIC_ROW = 'flex min-h-7 items-center gap-2 rounded-md px-2 text-md';
const BUTTON =
  'h-auto min-h-6 min-w-0 flex-1 justify-start px-0 text-left font-normal whitespace-normal after:absolute after:inset-0 hover:bg-transparent';

/** The shell's shortcut registry binding of one property key; the sidebar renders one per key. */
function PropertyShortcut({
  id,
  keys,
  label,
  scope,
  when,
  run,
}: {
  id: string;
  keys: string;
  label: string;
  scope: ShortcutBinding['scope'];
  when: () => boolean;
  run: () => void;
}) {
  useShortcut({ id, keys, label, group: 'CRM', scope, when, run });
  return null;
}

/** The website's editor: a field and Save in a popover (an empty field clears the website). */
function WebsitePopover({
  value,
  open,
  onOpenChange,
  onSave,
  children,
}: {
  value: string;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onSave: (website: string) => void;
  children: ReactElement;
}) {
  const id = useId();
  const [draft, setDraft] = useState(value);
  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        if (next) setDraft(value);
        onOpenChange(next);
      }}
    >
      <PopoverTrigger render={children} />
      <PopoverContent aria-label="Website" className="w-64 gap-0 p-2" initialFocus={true}>
        <form
          className="flex items-center gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            onSave(draft.trim());
            onOpenChange(false);
          }}
        >
          <label htmlFor={id} className="sr-only">
            Website
          </label>
          <Input
            id={id}
            value={draft}
            placeholder="example.com"
            maxLength={255}
            onChange={(event) => {
              setDraft(event.target.value);
            }}
            onKeyDown={(event) => {
              if (event.key === 'Escape') {
                event.stopPropagation();
                onOpenChange(false);
              }
            }}
          />
          <Button type="submit" size="sm" variant="primary">
            Save
          </Button>
        </form>
      </PopoverContent>
    </Popover>
  );
}

/**
 * The company's properties as compact click-to-edit rows, the mockup's `coProps`: Stage, Owner,
 * Next action, Source (read only) and Website. A row opens CG1's shared picker in a popover; Stage
 * goes through `useDealTransition`, so Won and Lost ask for their reason first. On the page the
 * rows stack in the right column; in the drawer (`compact`) they sit in a two-column grid.
 * `shortcuts` registers S, A and N (only for what can be changed) on that scope.
 */
export function CompanyPropertiesSidebar({
  company,
  summary,
  deal,
  pipeline,
  compact = false,
  shortcuts,
}: {
  company: Company;
  /** The selected deal's row in the company. */
  summary: DealSummary | undefined;
  deal: Deal | undefined;
  pipeline: Pipeline | undefined;
  /** The drawer: a two-column grid instead of a stack. */
  compact?: boolean;
  shortcuts?: { scope: ShortcutBinding['scope']; idPrefix: string } | undefined;
}) {
  const root = useRef<HTMLDListElement>(null);
  const [open, setOpen] = useState<Property>();
  const patch = useCompanyPatch(company.key);
  const transition = useDealTransition(company, deal);
  const nextChange = useNextActionChange(deal, company.name);
  // The next action is a Tasks task: with Tasks off the row and its shortcut are not offered (PL7).
  const tasks = usePluginEnabled('tasks');
  const { person } = usePerson(company.owner_id);
  // `n` on the board: the Next action row takes the focus once the deal has loaded.
  useFocusIntent('next-action', root, '[data-next-action-primary]:not(:disabled)');

  const selected = summary ? selectedOf(summary, deal) : undefined;
  const stage = pipeline?.stages.find((s) => s.key === selected?.stage);
  const stageName = stage?.name ?? selected?.stage ?? 'No open deal';
  const writable = !patch.writeState.disabled;
  const stageWorks = selected !== undefined && pipeline !== undefined && !transition.disabled;
  const action = deal?.next_action ?? null;
  const late = isOverdue(action?.due);
  const nextWorks = tasks && deal !== undefined && deal.status === 'open' && writable;
  const nextText = action
    ? `${KIND_LABEL[action.kind]} · ${action.due ? fmtDay(action.due) : '–'}${late ? ', overdue' : ''}`
    : nextWorks
      ? 'Set next action'
      : 'No next action';
  const ownerText = company.owner_id ? (person?.display_name ?? 'Loading name') : 'Assign';
  const source = deal?.source ?? company.source ?? 'Unknown';
  const website = company.website ?? '';
  const toggle = (property: Property) => (next: boolean) => {
    setOpen(next ? property : undefined);
  };
  const hint = (key: string, works: boolean) =>
    shortcuts && works ? { 'aria-keyshortcuts': key } : {};
  const kbd = (key: string, works: boolean) =>
    works ? (
      <kbd
        aria-hidden="true"
        className="pointer-events-none relative hidden font-sans text-2xs text-fg-3 group-focus-within:inline group-hover:inline"
      >
        {key}
      </kbd>
    ) : null;
  const iconBox = (node: ReactNode) => (
    <span className="flex size-4 shrink-0 items-center justify-center">{node}</span>
  );
  const dim = (empty: boolean, bad = false) => (bad ? ' text-bad-ink' : empty ? ' text-fg-3' : '');

  return (
    <div className="flex min-w-0 flex-col gap-3">
      {!compact && (
        <h2 className="text-2xs font-medium tracking-[0.06em] text-fg-3 uppercase">Properties</h2>
      )}
      <ClosePrompt transition={transition} pipeline={pipeline} company={company} />
      {shortcuts && (
        <>
          <PropertyShortcut
            id={`${shortcuts.idPrefix}-stage`}
            keys={DEAL_SHORTCUTS.stage.keys}
            label="Change stage"
            scope={shortcuts.scope}
            when={() => stageWorks && open === undefined}
            run={() => {
              setOpen('Stage');
            }}
          />
          <PropertyShortcut
            id={`${shortcuts.idPrefix}-owner`}
            keys={DEAL_SHORTCUTS.owner.keys}
            label="Change owner"
            scope={shortcuts.scope}
            when={() => writable && open === undefined}
            run={() => {
              setOpen('Owner');
            }}
          />
          <PropertyShortcut
            id={`${shortcuts.idPrefix}-next-action`}
            keys={DEAL_SHORTCUTS.nextAction.keys}
            label="Set next action"
            scope={shortcuts.scope}
            when={() => nextWorks && open === undefined}
            run={() => {
              setOpen('NextAction');
            }}
          />
        </>
      )}
      <dl
        ref={root}
        aria-label="Properties"
        className={compact ? 'grid grid-cols-2 gap-x-3 text-md' : 'flex flex-col text-md'}
      >
        <div className={ROW}>
          <dt className="sr-only">Stage</dt>
          <dd className="flex min-w-0 flex-1 items-center gap-2">
            {iconBox(<StageGlyph stage={selected?.stage} kind={stage?.kind} name={stage?.name} />)}
            <DealPropertyPopover
              property="Stage"
              stages={pipeline?.stages ?? []}
              current={selected?.stage}
              onPick={(key) => {
                const to = pipeline?.stages.find((s) => s.key === key);
                if (selected && to) transition.setStage(selected, to);
              }}
              open={open === 'Stage'}
              onOpenChange={toggle('Stage')}
              side="left"
              align="start"
            >
              <Button
                size="sm"
                variant="ghost"
                className={BUTTON}
                disabled={!stageWorks}
                aria-label={`Stage: ${stageName}`}
                {...hint(DEAL_SHORTCUTS.stage.hint, stageWorks)}
              >
                {stageName}
              </Button>
            </DealPropertyPopover>
          </dd>
          {kbd(DEAL_SHORTCUTS.stage.hint, stageWorks && shortcuts !== undefined)}
        </div>
        <div className={ROW}>
          <dt className="sr-only">Owner</dt>
          <dd className="flex min-w-0 flex-1 items-center gap-2">
            {iconBox(
              company.owner_id ? (
                <PersonAvatar userId={company.owner_id} size="sm" />
              ) : (
                <Icon icon={User} size={14} className="text-fg-3" />
              ),
            )}
            <DealPropertyPopover
              property="Owner"
              ownerId={company.owner_id ?? null}
              knownPeople={company.owner_id ? [{ id: company.owner_id }] : []}
              onPick={(owner_id) => {
                patch.mutate({ owner_id });
              }}
              open={open === 'Owner'}
              onOpenChange={toggle('Owner')}
              side="left"
              align="start"
            >
              <Button
                size="sm"
                variant="ghost"
                className={BUTTON + dim(!company.owner_id)}
                disabled={!writable}
                aria-label={`Owner: ${ownerText}`}
                {...hint(DEAL_SHORTCUTS.owner.hint, writable)}
              >
                {ownerText}
              </Button>
            </DealPropertyPopover>
            <ProvenanceMarker field={company.fields['owner_id']} label="Owner" />
          </dd>
          {kbd(DEAL_SHORTCUTS.owner.hint, writable && shortcuts !== undefined)}
        </div>
        {tasks && (
          <div className={ROW}>
            <dt className="sr-only">Next action</dt>
            <dd className="flex min-w-0 flex-1 flex-wrap items-center gap-x-2">
              {iconBox(
                <Icon
                  icon={CalendarClock}
                  size={14}
                  className={late ? 'text-bad-ink' : 'text-fg-3'}
                />,
              )}
              <DealPropertyPopover
                property="NextAction"
                hasCurrent={action !== null}
                allowCustom
                onPick={nextChange.apply}
                open={open === 'NextAction'}
                onOpenChange={toggle('NextAction')}
                side="left"
                align="start"
              >
                <Button
                  size="sm"
                  variant="ghost"
                  className={BUTTON + dim(action === null, late)}
                  disabled={!nextWorks || nextChange.pending}
                  data-next-action-primary=""
                  aria-label={`Next action: ${nextText}`}
                  {...hint(DEAL_SHORTCUTS.nextAction.hint, nextWorks)}
                >
                  {nextText}
                </Button>
              </DealPropertyPopover>
              {action ? (
                <span className="flex basis-full items-center gap-2 pl-6">
                  <NamedChip refId={action.task_key} />
                  {action.suggested ? <span className="text-fg-3">suggested</span> : null}
                </span>
              ) : null}
            </dd>
            {kbd(DEAL_SHORTCUTS.nextAction.hint, nextWorks && shortcuts !== undefined)}
          </div>
        )}
        <div className={STATIC_ROW}>
          <dt className="sr-only">Source</dt>
          <dd className="flex min-w-0 flex-1 items-center gap-2">
            {iconBox(<Icon icon={Info} size={14} className="text-fg-3" />)}
            <span className="min-w-0 break-words">{source}</span>
          </dd>
        </div>
        <div className={ROW}>
          <dt className="sr-only">Website</dt>
          <dd className="flex min-w-0 flex-1 items-center gap-2">
            {iconBox(<Icon icon={Globe} size={14} className="text-fg-3" />)}
            <WebsitePopover
              value={website}
              open={open === 'Website'}
              onOpenChange={toggle('Website')}
              onSave={(next) => {
                if (next !== website) patch.mutate({ website: next === '' ? null : next });
              }}
            >
              <Button
                size="sm"
                variant="ghost"
                className={BUTTON + dim(website === '')}
                disabled={!writable}
                aria-label={`Website: ${website || 'Add website'}`}
              >
                {website || 'Add website'}
              </Button>
            </WebsitePopover>
          </dd>
        </div>
      </dl>
      {patch.writeState.label && (
        <p role="status" className="text-sm text-fg-2">
          {patch.writeState.label}
        </p>
      )}
    </div>
  );
}
