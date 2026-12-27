import { Button, Input, cn } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useId, useState, type SyntheticEvent } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { createSegment, customersQuery, deleteSegment, patchSegment, segmentsQuery } from '../api';
import { filterWords } from '../format';
import { useSearchPatch } from '../hooks/useRevenueSearch';
import type { RevenueSearch } from '../search-params';
import type { CreateSegment, Segment, SegmentFilter } from '../types';
import { Panel, Table, TD, TH } from './Panel';
import { LoadError, Loading } from './parts';

const FIELD = 'flex min-w-0 flex-col gap-1 text-sm font-medium';
const SELECT =
  'h-control w-full rounded-sm border border-line-control bg-surface px-2 text-md text-fg';

/** A whole-dollar field to minor units; empty is no bound. */
const cents = (dollars: string): number | undefined =>
  dollars.trim() === '' ? undefined : Math.round(Number(dollars) * 100);
const count = (value: string): number | undefined =>
  value.trim() === '' ? undefined : Number(value);

const EMPTY = {
  name: '',
  plan: '',
  interval: '',
  mapped: '',
  seatsMin: '',
  seatsMax: '',
  mrrMin: '',
  mrrMax: '',
};

function NewSegment({ source, plans }: { source: string; plans: readonly string[] }) {
  const [form, setForm] = useState(EMPTY);
  const nameId = useId();
  const create = useMutation({ mutationFn: (body: CreateSegment) => createSegment(body) });
  const set = (key: keyof typeof EMPTY) => (value: string) => {
    setForm((previous) => ({ ...previous, [key]: value }));
  };
  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    if (form.name.trim() === '') return;
    const filter: SegmentFilter = {};
    if (form.plan) filter.plan = form.plan;
    if (form.interval) filter.interval = form.interval;
    if (form.mapped) filter.mapped = form.mapped === 'mapped';
    const bounds = {
      seats_min: count(form.seatsMin),
      seats_max: count(form.seatsMax),
      mrr_min: cents(form.mrrMin),
      mrr_max: cents(form.mrrMax),
    };
    for (const [key, value] of Object.entries(bounds)) {
      if (value !== undefined) Object.assign(filter, { [key]: value });
    }
    create.mutate(
      { name: form.name.trim(), filter },
      {
        onSuccess: () => {
          setForm(EMPTY);
        },
      },
    );
  };
  const number = (label: string, key: keyof typeof EMPTY) => (
    <label className={FIELD}>
      {label}
      <Input
        type="number"
        min={0}
        value={form[key]}
        onChange={(event) => {
          set(key)(event.target.value);
        }}
      />
    </label>
  );
  return (
    <Panel title="New segment" note="Filters of the customer list, saved by name">
      <form onSubmit={submit} className="grid gap-3" data-revenue-source={source}>
        <div className={FIELD}>
          <label htmlFor={nameId}>Segment name</label>
          <Input
            id={nameId}
            type="text"
            maxLength={100}
            value={form.name}
            onChange={(event) => {
              set('name')(event.target.value);
            }}
          />
        </div>
        <div className="grid grid-cols-[repeat(auto-fit,minmax(150px,1fr))] gap-3">
          <label className={FIELD}>
            Plan
            <select
              className={SELECT}
              value={form.plan}
              onChange={(event) => {
                set('plan')(event.target.value);
              }}
            >
              <option value="">Any plan</option>
              {plans.map((plan) => (
                <option key={plan} value={plan}>
                  {plan}
                </option>
              ))}
            </select>
          </label>
          <label className={FIELD}>
            Billing
            <select
              className={SELECT}
              value={form.interval}
              onChange={(event) => {
                set('interval')(event.target.value);
              }}
            >
              <option value="">Any billing</option>
              <option value="month">Monthly</option>
              <option value="quarter">Quarterly</option>
              <option value="year">Annual</option>
            </select>
          </label>
          <label className={FIELD}>
            Linked
            <select
              className={SELECT}
              value={form.mapped}
              onChange={(event) => {
                set('mapped')(event.target.value);
              }}
            >
              <option value="">Any</option>
              <option value="mapped">Mapped to a company</option>
              <option value="unmapped">Unmapped</option>
            </select>
          </label>
          {number('Seats from', 'seatsMin')}
          {number('Seats to', 'seatsMax')}
          {number('MRR from ($)', 'mrrMin')}
          {number('MRR to ($)', 'mrrMax')}
        </div>
        <div className="flex items-center gap-3">
          <Button type="submit" size="sm" disabled={form.name.trim() === '' || create.isPending}>
            Save segment
          </Button>
          {create.isError ? (
            <span role="alert" className="text-bad-ink">
              The segment could not be saved.
            </span>
          ) : null}
        </div>
      </form>
    </Panel>
  );
}

function SegmentRow({ segment, canChange }: { segment: Segment; canChange: boolean }) {
  const patch = useSearchPatch<RevenueSearch>();
  const [renaming, setRenaming] = useState<string | null>(null);
  const rename = useMutation({ mutationFn: (name: string) => patchSegment(segment, { name }) });
  const remove = useMutation({ mutationFn: () => deleteSegment(segment) });
  const commit = () => {
    const name = renaming?.trim();
    setRenaming(null);
    if (name && name !== segment.name) rename.mutate(name);
  };
  return (
    <tr className="group/row">
      <td className={TD}>
        {renaming === null ? (
          segment.name
        ) : (
          <Input
            ref={(node) => {
              node?.focus();
            }}
            aria-label={`Rename ${segment.name}`}
            maxLength={100}
            value={renaming}
            onChange={(event) => {
              setRenaming(event.target.value);
            }}
            onKeyDown={(event) => {
              if (event.key === 'Enter') commit();
              if (event.key === 'Escape') setRenaming(null);
            }}
            onBlur={commit}
          />
        )}
      </td>
      <td className={cn(TD, 'text-fg-2')}>{filterWords(segment.filter)}</td>
      <td className={TD}>
        <div className="flex items-center justify-end gap-1">
          <Button
            variant="ghost"
            size="sm"
            onClick={() => {
              patch({ tab: 'customers', segment: segment.id });
            }}
          >
            Apply
          </Button>
          {canChange ? (
            <>
              <Button
                variant="ghost"
                size="sm"
                onClick={() => {
                  setRenaming(segment.name);
                }}
              >
                Rename
              </Button>
              <Button
                variant="ghost"
                size="sm"
                disabled={remove.isPending}
                onClick={() => {
                  remove.mutate();
                }}
              >
                Delete
              </Button>
            </>
          ) : null}
        </div>
      </td>
    </tr>
  );
}

/**
 * The Segments tab (PRD-09 REV-FR-14; no mockup tab, so the mockup's panels, tables and chips):
 * the saved filters of the customer list. Save one with the form, apply it (the Customers tab with
 * `?segment=`; it also narrows the largest movements), rename or delete it. Only its creator or an
 * admin changes a segment (the server's rule, mirrored here by hiding the buttons).
 */
export function SegmentsTab({ source }: { source: string; search: RevenueSearch }) {
  const user = useCurrentUser();
  const segments = useQuery(segmentsQuery());
  const customers = useQuery(customersQuery(source));
  const plans = [
    ...new Set((customers.data?.items ?? []).flatMap((c) => (c.plan ? [c.plan] : []))),
  ].sort();
  const items = segments.data?.items;
  return (
    <div className="grid gap-4" data-revenue-tab="segments" data-revenue-source={source}>
      <NewSegment source={source} plans={plans} />
      <Panel title="Saved segments">
        {!items ? (
          segments.isError ? (
            <LoadError what="The segments" />
          ) : (
            <Loading />
          )
        ) : items.length === 0 ? (
          <p className="text-fg-3">No saved segments yet.</p>
        ) : (
          <Table>
            <thead>
              <tr>
                <th className={TH}>Name</th>
                <th className={TH}>Filters</th>
                <th className={TH}>
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {items.map((segment) => (
                <SegmentRow
                  key={segment.id}
                  segment={segment}
                  canChange={segment.mine || user.role === 'admin'}
                />
              ))}
            </tbody>
          </Table>
        )}
      </Panel>
    </div>
  );
}
