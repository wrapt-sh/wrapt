import {
  Button,
  cn,
  Input,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Suspense, useId, useState } from 'react';
import { AUDIT_CATEGORIES, type AdminSearch } from '@/shell/routes/search-params';
import { PeoplePicker } from '@/shell/sdk';
import { useShellServices } from '@/shell/services';
import { eventTypesQuery } from './api';
import { categoryLabels } from './AuditValues';
import { instantFromLocal, localDateTime, rangeLabels } from './search';

function FilterSelect({
  label,
  value,
  items,
  onChange,
}: {
  label: string;
  value: string;
  items: { value: string; label: string }[];
  onChange: (value: string) => void;
}) {
  return (
    <Select
      items={items}
      value={value}
      onValueChange={(next) => {
        if (next !== null) onChange(next);
      }}
    >
      <SelectTrigger aria-label={label} className="w-auto min-w-28">
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {items.map((item) => (
          <SelectItem key={item.value} value={item.value}>
            {item.label}
          </SelectItem>
        ))}
      </SelectContent>
    </Select>
  );
}

export function AuditFilterBar({
  search,
  zone,
  onChange,
  onRangeError,
}: {
  search: AdminSearch;
  zone: string;
  onChange: (patch: Partial<AdminSearch>) => void;
  onRangeError: (error: string | undefined) => void;
}) {
  const { api } = useShellServices();
  const types = useQuery(eventTypesQuery(api));
  const suggestionsId = useId();
  const custom = search.range === 'custom' || (!search.range && Boolean(search.from || search.to));
  const [fromInput, setFromInput] = useState<string>();
  const [toInput, setToInput] = useState<string>();
  const from = fromInput ?? localDateTime(search.from, zone);
  const to = toInput ?? localDateTime(search.to, zone);
  const applyTime = (field: 'from' | 'to', value: string) => {
    if (field === 'from') setFromInput(value);
    else setToInput(value);
    const first = field === 'from' ? value : from;
    const last = field === 'to' ? value : to;
    const fromInstant = instantFromLocal(first, zone),
      toInstant = instantFromLocal(last, zone);
    const error =
      (first && !fromInstant) || (last && !toInstant)
        ? 'Choose a valid time in your time zone.'
        : fromInstant && toInstant && fromInstant >= toInstant
          ? 'From must be before To.'
          : undefined;
    onRangeError(error);
    if (!error) onChange({ range: 'custom', from: fromInstant, to: toInstant });
  };
  return (
    <div role="region" aria-label="Audit filters" className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-1.5">
        {AUDIT_CATEGORIES.map((category) => {
          const active = search.category?.includes(category) ?? false;
          return (
            <Button
              key={category}
              size="sm"
              variant="ghost"
              aria-pressed={active}
              className={cn(
                'h-6.5 rounded-full border border-line-2 px-2.25 text-sm text-fg-2',
                active && 'border-fg bg-fg text-bg hover:bg-fg hover:text-bg',
              )}
              onClick={() => {
                onChange({
                  category: active
                    ? search.category?.filter((item) => item !== category)
                    : [...(search.category ?? []), category],
                });
              }}
            >
              {categoryLabels[category]}
            </Button>
          );
        })}
        <Suspense fallback={<span className="text-sm text-fg-2">Loading actor filter…</span>}>
          <PeoplePicker
            label="Actor"
            placeholder="Any actor"
            value={search.actor ?? null}
            allowNone
            noneLabel="Any actor"
            onChange={(actor) => {
              onChange({ actor: actor ?? undefined });
            }}
          />
        </Suspense>
        <FilterSelect
          label="Actor type"
          value={search.actor_type ?? 'any'}
          items={[
            { value: 'any', label: 'Any actor type' },
            { value: 'user', label: 'User' },
            { value: 'agent', label: 'Agent' },
            { value: 'integration', label: 'Integration' },
            { value: 'system', label: 'System' },
          ]}
          onChange={(value) => {
            onChange({
              actor_type: value === 'any' ? undefined : (value as AdminSearch['actor_type']),
            });
          }}
        />
        <FilterSelect
          label="Outcome"
          value={search.outcome ?? 'any'}
          items={[
            { value: 'any', label: 'Any outcome' },
            { value: 'success', label: 'Success' },
            { value: 'denied', label: 'Denied' },
            { value: 'failed', label: 'Failed' },
          ]}
          onChange={(value) => {
            onChange({ outcome: value === 'any' ? undefined : (value as AdminSearch['outcome']) });
          }}
        />
        <FilterSelect
          label="Time range"
          value={search.range ?? (custom || search.from || search.to ? 'custom' : 'any')}
          items={[
            { value: 'any', label: 'Any time' },
            ...Object.entries(rangeLabels).map(([value, label]) => ({ value, label })),
            { value: 'custom', label: 'Custom' },
          ]}
          onChange={(value) => {
            setFromInput(undefined);
            setToInput(undefined);
            onRangeError(undefined);
            onChange({
              range: value === 'any' ? undefined : (value as AdminSearch['range']),
              from: undefined,
              to: undefined,
            });
          }}
        />
      </div>
      <div className="flex flex-wrap items-center gap-1.5">
        <Input
          aria-label="Agent reference"
          placeholder="Agent reference"
          className="w-40"
          value={search.agent ?? ''}
          onChange={(e) => {
            onChange({ agent: e.target.value || undefined });
          }}
        />
        <Input
          aria-label="Subject"
          placeholder="Subject reference"
          className="w-40"
          value={search.subject ?? ''}
          onChange={(e) => {
            onChange({ subject: e.target.value || undefined });
          }}
        />
        <Input
          aria-label="Action"
          placeholder="Action or prefix.*"
          className="w-56"
          list={suggestionsId}
          value={search.action ?? ''}
          onChange={(e) => {
            onChange({ action: e.target.value || undefined });
          }}
        />
        <datalist id={suggestionsId}>
          {types.data?.items.map((type) => (
            <option key={type.type} value={type.type}>
              {type.type}
            </option>
          ))}
        </datalist>
        {custom && (
          <>
            <label
              htmlFor={`${suggestionsId}-from`}
              className="flex items-center gap-1.5 text-sm text-fg-2"
            >
              From
              <Input
                id={`${suggestionsId}-from`}
                type="datetime-local"
                value={from}
                onChange={(e) => {
                  applyTime('from', e.target.value);
                }}
              />
            </label>
            <label
              htmlFor={`${suggestionsId}-to`}
              className="flex items-center gap-1.5 text-sm text-fg-2"
            >
              To
              <Input
                id={`${suggestionsId}-to`}
                type="datetime-local"
                value={to}
                onChange={(e) => {
                  applyTime('to', e.target.value);
                }}
              />
            </label>
            <span className="text-sm text-fg-2">{zone}</span>
          </>
        )}
      </div>
    </div>
  );
}
