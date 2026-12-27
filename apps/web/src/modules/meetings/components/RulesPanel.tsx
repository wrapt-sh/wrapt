import { Icon, Input, Switch } from '@wrapt/ui';
import { X } from 'lucide-react';
import { useId, useState, type ReactNode } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { useRuleWrites } from '../hooks/useRuleWrites';
import type { RecorderRules } from '../types';
import { FilterChip } from './FilterChip';
import { Panel } from './Panel';

const ONLY_ADMINS = 'Only an admin can change the rules';
/** The most markers a list holds and the longest marker (the setting's own limits). */
const MAX_MARKERS = 20;
const MAX_MARKER_LENGTH = 80;

/** The mockup's `.src-toggle` row: a switch, a label and a faint description. */
function RuleRow({
  label,
  description,
  checked,
  disabled,
  title,
  onChange,
  children,
}: {
  label: string;
  description: string;
  checked: boolean;
  disabled: boolean;
  title?: string | undefined;
  onChange?: (next: boolean) => void;
  children?: ReactNode;
}) {
  const id = useId();
  return (
    <div className="flex items-start gap-2.5 border-t border-line py-2.5">
      <Switch
        id={id}
        checked={checked}
        disabled={disabled}
        aria-describedby={`${id}-d`}
        className="mt-0.5 h-3.75 w-6.5 [&_[data-slot=switch-thumb]]:size-2.75 data-checked:[&_[data-slot=switch-thumb]]:translate-x-2.75"
        {...(title ? { title } : {})}
        onCheckedChange={(next) => {
          onChange?.(next);
        }}
      />
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <label htmlFor={id} className="text-[12.5px]">
          {label}
        </label>
        <span id={`${id}-d`} className="text-xs text-fg-3">
          {description}
        </span>
        {children}
      </div>
    </div>
  );
}

function Markers({
  markers,
  editable,
  onChange,
}: {
  markers: readonly string[];
  editable: boolean;
  onChange: (next: string[]) => void;
}) {
  const [draft, setDraft] = useState('');
  const add = (): void => {
    const word = draft.trim().slice(0, MAX_MARKER_LENGTH);
    setDraft('');
    if (word === '' || markers.length >= MAX_MARKERS) return;
    if (markers.some((m) => m.toLowerCase() === word.toLowerCase())) return;
    onChange([...markers, word]);
  };
  return (
    <div className="mt-1.5 flex flex-wrap items-center gap-1.5">
      {markers.map((marker) => (
        <span
          key={marker}
          className="inline-flex h-5.5 items-center gap-1 rounded-sm bg-sunken pr-1 pl-2 font-mono text-xs text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]"
        >
          {marker}
          {editable && (
            <button
              type="button"
              aria-label={`Remove ${marker}`}
              onClick={() => {
                onChange(markers.filter((m) => m !== marker));
              }}
              className="grid size-4 place-items-center rounded-xs text-fg-3 hover:text-fg focus-visible:outline-2 focus-visible:outline-accent"
            >
              <Icon icon={X} size={11} />
            </button>
          )}
        </span>
      ))}
      {editable && markers.length < MAX_MARKERS && (
        <Input
          aria-label="Add a marker"
          placeholder="Add a word"
          value={draft}
          maxLength={MAX_MARKER_LENGTH}
          onChange={(e) => {
            setDraft(e.target.value);
          }}
          onKeyDown={(e) => {
            if (e.key === 'Enter') {
              e.preventDefault();
              add();
            }
          }}
          className="h-6 w-32 text-xs"
        />
      )}
    </div>
  );
}

const FIXED = [
  ['Private calendar events are imported as private', 'The calendar says which events are private'],
  ['Internal 1:1s are imported as private', 'Only the two people can read them'],
  ['Meetings every internal invitee declined are not imported', 'Nobody from the company went'],
] as const;

/**
 * The mockup's Rules panel, with the M0 rules of the plan (D6): hosted by others, the opt-out
 * markers and what they do, and the fixed rules, on and locked. Only admins change the editable
 * ones; everyone else sees them.
 */
export function RulesPanel({ rules }: { rules: RecorderRules }) {
  const admin = useCurrentUser().role === 'admin';
  const save = useRuleWrites();
  const locked = admin ? undefined : ONLY_ADMINS;
  return (
    <Panel title="Rules">
      <RuleRow
        label="Import meetings hosted by others"
        description="Notes of meetings organised outside the company"
        checked={rules.import_hosted_by_others}
        disabled={!admin}
        title={locked}
        onChange={(next) => {
          void save({ import_hosted_by_others: next });
        }}
      />
      <div className="flex flex-col gap-1.5 border-t border-line py-2.5">
        <span className="text-[12.5px]">Opt-out markers</span>
        <span className="text-xs text-fg-3">
          A title or description with one of these words is not imported as usual
        </span>
        <Markers
          markers={rules.opt_out_markers}
          editable={admin}
          onChange={(next) => {
            void save({ opt_out_markers: next });
          }}
        />
        <div role="group" aria-label="What a marker does" className="mt-1 flex gap-1.5">
          {(
            [
              ['private', 'Make private'],
              ['skip', "Don't import"],
            ] as const
          ).map(([value, label]) => (
            <ActionChip
              key={value}
              label={label}
              active={rules.opt_out_action === value}
              disabled={!admin}
              onClick={() => {
                void save({ opt_out_action: value });
              }}
            />
          ))}
        </div>
      </div>
      {FIXED.map(([label, description]) => (
        <RuleRow
          key={label}
          label={label}
          description={description}
          checked
          disabled
          title="Always on: a fixed rule, it cannot be changed here"
        />
      ))}
    </Panel>
  );
}

function ActionChip({
  label,
  active,
  disabled,
  onClick,
}: {
  label: string;
  active: boolean;
  disabled: boolean;
  onClick: () => void;
}) {
  return disabled ? (
    <button
      type="button"
      disabled
      aria-pressed={active}
      title={ONLY_ADMINS}
      className="inline-flex h-6 items-center rounded-md border border-line-2 px-2.25 text-sm font-medium text-fg-2 opacity-55 aria-pressed:border-accent/35 aria-pressed:bg-accent-soft aria-pressed:text-accent-ink"
    >
      {label}
    </button>
  ) : (
    <FilterChip active={active} onClick={onClick}>
      {label}
    </FilterChip>
  );
}
