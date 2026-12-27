import { Button, Input } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useState, type SyntheticEvent } from 'react';
import {
  createExclusion,
  createMrrOverride,
  createPriceOverride,
  deleteExclusion,
  deleteMrrOverride,
  deletePriceOverride,
  exclusionsQuery,
  mrrOverridesQuery,
  patchSeatSettings,
  priceOverridesQuery,
  seatSettingsQuery,
  statusQuery,
} from '../../api';
import { dayStart, moneyFull } from '../../format';
import type { RevenueSourceSummary as Source, SeatSettings } from '../../types';
import { Panel, Table, TD, TH } from '../Panel';
import { Faint, LoadError, Loading } from '../parts';
import {
  describeError,
  FIELD,
  InlineError,
  ReadOnlyNote,
  reasonOf,
  SELECT,
  Text,
  useRevenueAdmin,
} from './kit';
import { toApiError } from '@wrapt/api-client/query';

const day = (iso: string): string => iso.slice(0, 10);

/** The sources of the page's forms: the status read's, which every revenue reader may make. */
function useSources(): readonly Source[] {
  return useQuery(statusQuery()).data?.sources ?? [];
}

function SourceSelect({
  sources,
  value,
  onChange,
  disabled,
}: {
  sources: readonly Source[];
  value: string;
  onChange: (key: string) => void;
  disabled: boolean;
}) {
  return (
    <label className={FIELD}>
      Source
      <select
        className={SELECT}
        disabled={disabled}
        value={value || sources[0]?.key || ''}
        onChange={(event) => {
          onChange(event.target.value);
        }}
      >
        {sources.map((source) => (
          <option key={source.key} value={source.key}>
            {source.label}
          </option>
        ))}
      </select>
    </label>
  );
}

const labelOf = (sources: readonly Source[], key: string): string =>
  sources.find((s) => s.key === key)?.label ?? key;

const FORM = 'grid grid-cols-[repeat(auto-fit,minmax(170px,1fr))] items-end gap-3';

function DeleteButton({ disabled, onClick }: { disabled: boolean; onClick: () => void }) {
  return (
    <Button variant="ghost" size="sm" disabled={disabled} onClick={onClick}>
      Delete
    </Button>
  );
}

function PriceOverrides({ admin, sources }: { admin: boolean; sources: readonly Source[] }) {
  const list = useQuery(priceOverridesQuery());
  const [form, setForm] = useState({
    source: '',
    price: '',
    category: '',
    kind: '',
    unlimited: '',
  });
  const set = (key: keyof typeof form) => (value: string) => {
    setForm((previous) => ({ ...previous, [key]: value }));
  };
  const create = useMutation({
    mutationFn: (input: Parameters<typeof createPriceOverride>[0]) => createPriceOverride(input),
  });
  const remove = useMutation({
    mutationFn: (input: Parameters<typeof deletePriceOverride>[0]) => deletePriceOverride(input),
  });
  const sourceKey = form.source || sources[0]?.key || '';
  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    if (!sourceKey || form.price.trim() === '') return;
    create.mutate(
      {
        source: sourceKey,
        price_id: form.price.trim(),
        ...(form.category.trim() ? { override_category: form.category.trim() } : {}),
        ...(form.kind ? { override_kind: form.kind } : {}),
        ...(form.unlimited ? { override_unlimited: form.unlimited === 'force' } : {}),
      },
      {
        onSuccess: () => {
          setForm({ source: form.source, price: '', category: '', kind: '', unlimited: '' });
        },
      },
    );
  };
  const items = list.data?.items;
  const failed = create.isError ? create.error : remove.isError ? remove.error : undefined;
  return (
    <Panel title="Price overrides" note="Classify a Stripe price by hand">
      {admin ? null : <ReadOnlyNote>Only revenue admins change overrides.</ReadOnlyNote>}
      {!items ? (
        list.isError ? (
          <LoadError what="The price overrides" />
        ) : (
          <Loading />
        )
      ) : items.length === 0 ? (
        <p className="mb-3 text-fg-3">No price overrides.</p>
      ) : (
        <div className="mb-3">
          <Table>
            <thead>
              <tr>
                <th className={TH}>Source</th>
                <th className={TH}>Price</th>
                <th className={TH}>Category</th>
                <th className={TH}>Kind</th>
                <th className={TH}>Unlimited</th>
                <th className={TH}>
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {items.map((row) => (
                <tr key={row.id} className="group/row">
                  <td className={TD}>{labelOf(sources, row.source)}</td>
                  <td className={TD}>{row.price_id}</td>
                  <td className={TD}>{row.override_category || '–'}</td>
                  <td className={TD}>{row.override_kind || '–'}</td>
                  <td className={TD}>
                    {row.override_unlimited == null
                      ? '–'
                      : row.override_unlimited
                        ? 'Forced'
                        : 'Denied'}
                  </td>
                  <td className={`${TD} text-right`}>
                    {admin ? (
                      <DeleteButton
                        disabled={remove.isPending}
                        onClick={() => {
                          remove.mutate(row);
                        }}
                      />
                    ) : null}
                  </td>
                </tr>
              ))}
            </tbody>
          </Table>
        </div>
      )}
      <form onSubmit={submit} className="grid gap-3">
        <div className={FORM}>
          <SourceSelect
            sources={sources}
            value={form.source}
            onChange={set('source')}
            disabled={!admin}
          />
          <Text label="Price id" value={form.price} onChange={set('price')} disabled={!admin} />
          <Text
            label="Seat category"
            value={form.category}
            onChange={set('category')}
            disabled={!admin}
          />
          <label className={FIELD}>
            Line kind
            <select
              className={SELECT}
              disabled={!admin}
              value={form.kind}
              onChange={(event) => {
                set('kind')(event.target.value);
              }}
            >
              <option value="">Not overridden</option>
              <option value="paid_seat">Paid seat</option>
              <option value="free_seat">Free seat</option>
              <option value="metered">Metered</option>
              <option value="other">Other</option>
            </select>
          </label>
          <label className={FIELD}>
            Unlimited reading
            <select
              className={SELECT}
              disabled={!admin}
              value={form.unlimited}
              onChange={(event) => {
                set('unlimited')(event.target.value);
              }}
            >
              <option value="">Not overridden</option>
              <option value="force">Force unlimited</option>
              <option value="deny">Deny unlimited</option>
            </select>
          </label>
        </div>
        <div className="flex items-center gap-3">
          <Button
            type="submit"
            size="sm"
            disabled={!admin || !sourceKey || form.price.trim() === '' || create.isPending}
          >
            Add price override
          </Button>
          {failed ? (
            <InlineError>
              {describeError(failed, 'The change could not be saved.', (error) =>
                reasonOf(error) === 'overlapping_override'
                  ? 'This price already has an override.'
                  : undefined,
              )}
            </InlineError>
          ) : null}
        </div>
      </form>
    </Panel>
  );
}

const EMPTY_MRR = {
  source: '',
  subscription: '',
  mrr: '',
  from: '',
  to: '',
  reason: '',
  evidence: '',
};

function MrrOverrides({ admin, sources }: { admin: boolean; sources: readonly Source[] }) {
  const list = useQuery(mrrOverridesQuery());
  const [form, setForm] = useState(EMPTY_MRR);
  const set = (key: keyof typeof EMPTY_MRR) => (value: string) => {
    setForm((previous) => ({ ...previous, [key]: value }));
  };
  const create = useMutation({
    mutationFn: (input: Parameters<typeof createMrrOverride>[0]) => createMrrOverride(input),
  });
  const remove = useMutation({
    mutationFn: (input: Parameters<typeof deleteMrrOverride>[0]) => deleteMrrOverride(input),
  });
  const sourceKey = form.source || sources[0]?.key || '';
  const complete =
    sourceKey !== '' &&
    form.subscription.trim() !== '' &&
    form.mrr.trim() !== '' &&
    form.from !== '' &&
    form.reason.trim() !== '';
  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    if (!complete) return;
    create.mutate(
      {
        source: sourceKey,
        stripe_subscription_id: form.subscription.trim(),
        mrr_cents: Math.round(Number(form.mrr) * 100),
        effective_from: dayStart(form.from),
        ...(form.to ? { effective_to: dayStart(form.to) } : {}),
        reason: form.reason.trim(),
        ...(form.evidence.trim() ? { evidence: form.evidence.trim() } : {}),
      },
      {
        onSuccess: () => {
          setForm({ ...EMPTY_MRR, source: form.source });
        },
      },
    );
  };
  const items = list.data?.items;
  const failed = create.isError ? create.error : remove.isError ? remove.error : undefined;
  return (
    <Panel title="MRR overrides" note="Replace the computed MRR of one subscription for a range">
      {admin ? null : <ReadOnlyNote>Only revenue admins change overrides.</ReadOnlyNote>}
      {!items ? (
        list.isError ? (
          <LoadError what="The MRR overrides" />
        ) : (
          <Loading />
        )
      ) : items.length === 0 ? (
        <p className="mb-3 text-fg-3">No MRR overrides.</p>
      ) : (
        <div className="mb-3">
          <Table>
            <thead>
              <tr>
                <th className={TH}>Source</th>
                <th className={TH}>Subscription</th>
                <th className={TH}>From</th>
                <th className={TH}>To</th>
                <th className={TH}>MRR</th>
                <th className={TH}>Reason</th>
                <th className={TH}>
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {items.map((row) => (
                <tr key={row.id} className="group/row">
                  <td className={TD}>{labelOf(sources, row.source)}</td>
                  <td className={TD}>{row.stripe_subscription_id}</td>
                  <td className={TD}>{day(row.effective_from)}</td>
                  <td className={TD}>{row.effective_to ? day(row.effective_to) : 'Open'}</td>
                  <td className={`${TD} tabular-nums`}>{moneyFull(row.mrr_cents, row.currency)}</td>
                  <td className={TD}>
                    <div>{row.reason}</div>
                    {row.evidence ? <Faint>{row.evidence}</Faint> : null}
                  </td>
                  <td className={`${TD} text-right`}>
                    {admin ? (
                      <DeleteButton
                        disabled={remove.isPending}
                        onClick={() => {
                          remove.mutate(row);
                        }}
                      />
                    ) : null}
                  </td>
                </tr>
              ))}
            </tbody>
          </Table>
        </div>
      )}
      <form onSubmit={submit} className="grid gap-3">
        <div className={FORM}>
          <SourceSelect
            sources={sources}
            value={form.source}
            onChange={set('source')}
            disabled={!admin}
          />
          <Text
            label="Subscription id"
            value={form.subscription}
            onChange={set('subscription')}
            disabled={!admin}
          />
          <Text
            label="MRR ($)"
            type="number"
            value={form.mrr}
            onChange={set('mrr')}
            disabled={!admin}
          />
          <Text
            label="From"
            type="date"
            value={form.from}
            onChange={set('from')}
            disabled={!admin}
          />
          <Text
            label="To (optional)"
            type="date"
            value={form.to}
            onChange={set('to')}
            disabled={!admin}
          />
          <Text label="Reason" value={form.reason} onChange={set('reason')} disabled={!admin} />
          <Text
            label="Evidence (optional)"
            value={form.evidence}
            onChange={set('evidence')}
            disabled={!admin}
          />
        </div>
        <div className="flex items-center gap-3">
          <Button type="submit" size="sm" disabled={!admin || !complete || create.isPending}>
            Add MRR override
          </Button>
          {failed ? (
            <InlineError>
              {describeError(failed, 'The change could not be saved.', (error) => {
                if (reasonOf(error) === 'overlapping_override')
                  return 'An override of this subscription already covers part of that range.';
                if (
                  error.status === 422 &&
                  error.problem?.errors?.some((e) => e.pointer === '/stripe_subscription_id')
                )
                  return 'Stripe has not reported this subscription for this source.';
                return undefined;
              })}
            </InlineError>
          ) : null}
        </div>
      </form>
    </Panel>
  );
}

function Exclusions({ admin, sources }: { admin: boolean; sources: readonly Source[] }) {
  const list = useQuery(exclusionsQuery());
  const [form, setForm] = useState({ source: '', pattern: '', note: '' });
  const set = (key: keyof typeof form) => (value: string) => {
    setForm((previous) => ({ ...previous, [key]: value }));
  };
  const create = useMutation({
    mutationFn: (input: Parameters<typeof createExclusion>[0]) => createExclusion(input),
  });
  const remove = useMutation({
    mutationFn: (input: Parameters<typeof deleteExclusion>[0]) => deleteExclusion(input),
  });
  const sourceKey = form.source || sources[0]?.key || '';
  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    if (!sourceKey || form.pattern.trim() === '') return;
    create.mutate(
      {
        source: sourceKey,
        pattern: form.pattern.trim(),
        ...(form.note.trim() ? { note: form.note.trim() } : {}),
      },
      {
        onSuccess: () => {
          setForm({ source: form.source, pattern: '', note: '' });
        },
      },
    );
  };
  const items = list.data?.items;
  const failed = create.isError ? create.error : remove.isError ? remove.error : undefined;
  return (
    <Panel title="Exclusions" note="Customer emails left out of every MRR figure (SQL LIKE)">
      {admin ? null : <ReadOnlyNote>Only revenue admins change overrides.</ReadOnlyNote>}
      {!items ? (
        list.isError ? (
          <LoadError what="The exclusions" />
        ) : (
          <Loading />
        )
      ) : items.length === 0 ? (
        <p className="mb-3 text-fg-3">No exclusions.</p>
      ) : (
        <div className="mb-3">
          <Table>
            <thead>
              <tr>
                <th className={TH}>Source</th>
                <th className={TH}>Pattern</th>
                <th className={TH}>Note</th>
                <th className={TH}>
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {items.map((row) => (
                <tr key={row.id} className="group/row">
                  <td className={TD}>{labelOf(sources, row.source)}</td>
                  <td className={TD}>{row.pattern}</td>
                  <td className={`${TD} text-fg-2`}>{row.note ?? '–'}</td>
                  <td className={`${TD} text-right`}>
                    {admin ? (
                      <DeleteButton
                        disabled={remove.isPending}
                        onClick={() => {
                          remove.mutate(row);
                        }}
                      />
                    ) : null}
                  </td>
                </tr>
              ))}
            </tbody>
          </Table>
        </div>
      )}
      <form onSubmit={submit} className="grid gap-3">
        <div className={FORM}>
          <SourceSelect
            sources={sources}
            value={form.source}
            onChange={set('source')}
            disabled={!admin}
          />
          <Text
            label="Email pattern"
            value={form.pattern}
            onChange={set('pattern')}
            disabled={!admin}
          />
          <Text
            label="Note (optional)"
            value={form.note}
            onChange={set('note')}
            disabled={!admin}
          />
        </div>
        <div className="flex items-center gap-3">
          <Button
            type="submit"
            size="sm"
            disabled={!admin || !sourceKey || form.pattern.trim() === '' || create.isPending}
          >
            Add exclusion
          </Button>
          {failed ? (
            <InlineError>
              {describeError(failed, 'The change could not be saved.', (error) =>
                reasonOf(error) === 'already_exists'
                  ? 'This pattern is already excluded for this source.'
                  : undefined,
              )}
            </InlineError>
          ) : null}
        </div>
      </form>
    </Panel>
  );
}

/** The form of one source's seat settings; remounted (drafts reset) when the version changes. */
function SeatForm({
  settings,
  label,
  admin,
  onSave,
  busy,
}: {
  settings: SeatSettings;
  label: string;
  admin: boolean;
  onSave: (patch: { seat_metadata_key: string; unlimited_free_threshold: number }) => void;
  busy: boolean;
}) {
  const [key, setKey] = useState(settings.seat_metadata_key);
  const [threshold, setThreshold] = useState(String(settings.unlimited_free_threshold));
  const valid = key.trim() !== '' && threshold.trim() !== '' && Number(threshold) >= 0;
  const changed =
    key.trim() !== settings.seat_metadata_key ||
    Number(threshold) !== settings.unlimited_free_threshold;
  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    if (valid && changed)
      onSave({ seat_metadata_key: key.trim(), unlimited_free_threshold: Number(threshold) });
  };
  return (
    <form onSubmit={submit} className="flex flex-wrap items-end gap-3">
      <label className={FIELD}>
        {`Seat metadata key, ${label}`}
        <Input
          type="text"
          disabled={!admin}
          value={key}
          onChange={(event) => {
            setKey(event.target.value);
          }}
        />
      </label>
      <label className={FIELD}>
        {`Unlimited threshold, ${label}`}
        <Input
          type="number"
          min={0}
          disabled={!admin}
          value={threshold}
          onChange={(event) => {
            setThreshold(event.target.value);
          }}
        />
      </label>
      <Button type="submit" size="sm" disabled={!admin || !valid || !changed || busy}>
        {`Save ${label}`}
      </Button>
    </form>
  );
}

function SeatRow({ source, admin }: { source: Source; admin: boolean }) {
  const settings = useQuery(seatSettingsQuery(source.key));
  const [saved, setSaved] = useState(false);
  const save = useMutation({
    mutationFn: (patch: { seat_metadata_key: string; unlimited_free_threshold: number }) => {
      if (!settings.data) throw new Error('The seat settings are not loaded');
      return patchSeatSettings(settings.data, patch);
    },
    onMutate: () => {
      setSaved(false);
    },
    onSuccess: () => {
      setSaved(true);
    },
  });
  const data = settings.data;
  return (
    <div className="border-b border-line py-3 first:pt-0 last:border-b-0 last:pb-0">
      {!data ? (
        settings.isError ? (
          <LoadError what={`The seat settings of ${source.label}`} />
        ) : (
          <Loading />
        )
      ) : (
        <SeatForm
          key={data.version}
          settings={data}
          label={source.label}
          admin={admin}
          busy={save.isPending}
          onSave={(patch) => {
            save.mutate(patch);
          }}
        />
      )}
      {saved ? (
        <p role="status" className="mt-2 text-good-ink">{`Saved ${source.label}.`}</p>
      ) : null}
      {save.isError ? (
        <InlineError className="mt-2">
          {describeError(save.error, 'The seat settings could not be saved.', (error) =>
            toApiError(error).kind === 'version_conflict'
              ? 'The seat settings changed since you opened them. They are reloaded.'
              : undefined,
          )}
        </InlineError>
      ) : null}
    </div>
  );
}

function SeatSettingsPanel({ admin, sources }: { admin: boolean; sources: readonly Source[] }) {
  return (
    <Panel title="Seat settings" note="How a source's seats are classified">
      {admin ? null : <ReadOnlyNote>Only revenue admins change seat settings.</ReadOnlyNote>}
      {sources.length === 0 ? (
        <p className="text-fg-3">No source is connected.</p>
      ) : (
        sources.map((source) => <SeatRow key={source.key} source={source} admin={admin} />)
      )}
    </Panel>
  );
}

/**
 * Settings: Overrides (DT7c-b S4, PRD-09 REV-FR-23): price overrides, MRR overrides, exclusions
 * and the seat settings of every source. People who may read but not write see the lists with the
 * controls disabled and the reason; a refusal from the server is shown too.
 */
export function OverridesSettings() {
  const admin = useRevenueAdmin();
  const sources = useSources();
  return (
    <div className="grid gap-4" data-revenue-settings="overrides">
      <PriceOverrides admin={admin} sources={sources} />
      <MrrOverrides admin={admin} sources={sources} />
      <Exclusions admin={admin} sources={sources} />
      <SeatSettingsPanel admin={admin} sources={sources} />
    </div>
  );
}
