import {
  Button,
  Input,
  Popover,
  PopoverContent,
  PopoverTitle,
  PopoverTrigger,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@wrapt/ui';
import { X } from 'lucide-react';
import { useId, useState } from 'react';
import { useShortcutScope } from '@/shell/keyboard/hooks';
import { inboxSearchSchema, type InboxSearch } from '@/shell/routes/search-params';
import type { ReviewFilters } from './api';
import { stateLabels } from './labels';

const scopes = [
  { value: 'mine', label: 'Waiting for me' },
  { value: 'all', label: 'All I can see' },
];
const states = [
  { value: 'pending', label: stateLabels.pending },
  { value: 'any', label: 'Any state' },
  ...Object.entries(stateLabels)
    .filter(([value]) => value !== 'pending')
    .map(([value, label]) => ({ value, label })),
];
// The examples of a build without plugins are a loop's.
const EXAMPLE_KIND = __WRAPT_CORE__ ? 'loops.post_draft' : 'tasks.edit';
const fields = [
  { key: 'kind', label: 'Kind', placeholder: EXAMPLE_KIND },
  { key: 'target', label: 'Target', placeholder: __WRAPT_CORE__ ? 'L-3' : 'T-1' },
  { key: 'source', label: 'Agent run', placeholder: 'TH-12, L-3/run-42 or user' },
] as const;
type Draft = Record<(typeof fields)[number]['key'], string>;

export function ReviewFilterBar({
  filters,
  count,
  onChange,
}: {
  filters: ReviewFilters;
  count: number;
  onChange: (patch: Partial<InboxSearch>) => void;
}) {
  const id = useId();
  const [open, setOpen] = useState(false);
  const [draft, setDraft] = useState<Draft>({ kind: '', target: '', source: '' });
  const [errors, setErrors] = useState<Partial<Draft>>({});
  useShortcutScope('overlay:review-filters', open);
  function apply() {
    const values = Object.fromEntries(
      fields.map(({ key }) => [key, draft[key].trim() || undefined]),
    );
    const parsed = inboxSearchSchema.parse(values);
    const nextErrors: Partial<Draft> = {};
    for (const { key, label } of fields) {
      if (values[key] && !parsed[key])
        nextErrors[key] =
          `Enter a valid ${label.toLowerCase()}${key === 'kind' ? `, such as ${EXAMPLE_KIND}` : ' reference'}.`;
    }
    setErrors(nextErrors);
    if (Object.keys(nextErrors).length) return;
    onChange({ kind: parsed.kind, target: parsed.target, source: parsed.source });
    setOpen(false);
  }
  const chips = [
    ...(filters.scope === 'all' ? [{ key: 'scope', text: 'All I can see' }] : []),
    ...(filters.state !== 'pending'
      ? [{ key: 'state', text: filters.state === 'any' ? 'Any state' : stateLabels[filters.state] }]
      : []),
    ...fields.flatMap(({ key, label }) =>
      filters[key] ? [{ key, text: `${label}: ${filters[key]}` }] : [],
    ),
    ...(filters.loop ? [{ key: 'loop', text: `Loop: ${filters.loop}` }] : []),
  ];
  return (
    <div
      role="region"
      aria-label="Review filters"
      className="flex flex-wrap items-center gap-2 border-b border-line px-3 py-2"
    >
      <Select
        items={scopes}
        value={filters.scope}
        onValueChange={(value) => {
          if (value) onChange({ scope: value === 'all' ? 'all' : undefined });
        }}
      >
        <SelectTrigger aria-label="Scope" className="max-w-full">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {scopes.map(({ value, label }) => (
            <SelectItem key={value} value={value}>
              {label}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <Select
        items={states}
        value={filters.state}
        onValueChange={(value) => {
          if (value) onChange({ state: inboxSearchSchema.parse({ state: value }).state });
        }}
      >
        <SelectTrigger aria-label="State" className="max-w-full">
          <SelectValue />
        </SelectTrigger>
        <SelectContent>
          {states.map(({ value, label }) => (
            <SelectItem key={value} value={value}>
              {label}
            </SelectItem>
          ))}
        </SelectContent>
      </Select>
      <Popover
        open={open}
        onOpenChange={(next) => {
          if (next) {
            setDraft({
              kind: filters.kind ?? '',
              target: filters.target ?? '',
              source: filters.source ?? '',
            });
            setErrors({});
          }
          setOpen(next);
        }}
      >
        <PopoverTrigger render={<Button size="sm" variant="ghost" />}>Filters</PopoverTrigger>
        <PopoverContent>
          <PopoverTitle>Filter proposals</PopoverTitle>
          <form
            className="flex flex-col gap-3"
            onSubmit={(event) => {
              event.preventDefault();
              apply();
            }}
          >
            {fields.map(({ key, label, placeholder }) => (
              <div key={key} className="flex flex-col gap-1">
                <label htmlFor={`${id}-${key}`} className="text-sm text-fg-2">
                  {label}
                </label>
                <Input
                  id={`${id}-${key}`}
                  placeholder={placeholder}
                  value={draft[key]}
                  aria-invalid={!!errors[key]}
                  aria-describedby={errors[key] ? `${id}-${key}-error` : undefined}
                  onChange={(event) => {
                    setDraft({ ...draft, [key]: event.target.value });
                  }}
                />
                {errors[key] && (
                  <p id={`${id}-${key}-error`} role="alert" className="text-sm text-bad-ink">
                    {errors[key]}
                  </p>
                )}
              </div>
            ))}
            <Button type="submit" size="sm">
              Apply
            </Button>
          </form>
        </PopoverContent>
      </Popover>
      {chips.map(({ key, text }) => (
        <span
          key={key}
          className="inline-flex items-center gap-1 rounded-md border border-line-2 bg-surface pl-2 text-sm text-fg-2"
        >
          {text}
          <Button
            size="icon-sm"
            variant="ghost"
            aria-label={`Remove ${key} filter`}
            onClick={() => {
              onChange({ [key]: undefined });
            }}
          >
            <X aria-hidden="true" className="size-3" />
          </Button>
        </span>
      ))}
      {filters.loop && <span className="text-sm text-fg-2">Filtering loaded proposals</span>}
      <span role="status" className="ml-auto text-sm text-fg-2 tabular-nums">
        {count} {count === 1 ? 'proposal' : 'proposals'}
      </span>
    </div>
  );
}
