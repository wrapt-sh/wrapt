import { toApiError } from '@wrapt/api-client/query';
import { Button, Input, Textarea } from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { createContext, use, useState, type SubmitEvent, type ReactNode } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { experimentQuery } from '../api';
import { useExperimentList } from '../hooks/useExperimentList';
import {
  audiencesQuery,
  catalogMetricsQuery,
  flagsQuery,
  propertiesQuery,
  propertyAaQuery,
} from '../requests';
import type { Experiment, NewMetric, NewVariant, UpdateBody } from '../types';
import { patchExperiment, qaCheck, setPropertyAa } from '../writes';
import { CheckRow, ErrorLine, Field, SELECT_CLASS, decimal, errorText } from './form';
import { PowerCalculator } from './PowerCalculator';

/*
 * The inline editors of the "Ready to launch?" checklist (DT10b B4a). Each one is a
 * small form under its checklist item: it saves through `PATCH /ab/{key}` (a merge patch, with the
 * experiment's version as `If-Match`) or the one command the item has (`:qa`, the A/A waiver,
 * `:plan`); the checklist is recomputed by the server and read again, so the item flips by itself.
 * They are not in the mockup, so they reuse its `.sec` and field patterns.
 */

export type EditorKey =
  | 'hypothesis'
  | 'variants'
  | 'metrics'
  | 'plan'
  | 'flag'
  | 'qa'
  | 'dependencies'
  | 'overlap'
  | 'aa'
  | 'price_signoff'
  | 'audience'
  | 'price';

/** The editor a checklist item opens; items that are only a computed fact have none. */
export function editorFor(itemKey: string): EditorKey | undefined {
  switch (itemKey) {
    case 'hypothesis':
    case 'variants':
    case 'metrics':
    case 'plan':
    case 'flag':
    case 'qa':
    case 'overlap':
    case 'aa':
    case 'price_signoff':
      return itemKey;
    case 'dependencies':
    case 'dependency':
      return 'dependencies';
    default:
      return undefined;
  }
}

const TITLE: Record<EditorKey, string> = {
  hypothesis: 'Hypothesis',
  variants: 'Variants',
  metrics: 'Metrics',
  plan: 'Plan',
  flag: 'Feature flag',
  qa: 'QA',
  dependencies: 'Dependencies',
  overlap: 'Overlap',
  aa: 'A/A test',
  price_signoff: 'Price sign-off',
  audience: 'Audience and coverage',
  price: 'Price change',
};

/**
 * What an open editor knows about its place: the conflict a save ran into and how to reload the
 * latest experiment. The editor's values and its version are read together, when it
 * opens or reloads, so a save never sends newer-version-with-older-values.
 */
interface EditorSession {
  conflict: boolean;
  setConflict: (on: boolean) => void;
  reload: () => void;
}
const EditorSessionContext = createContext<EditorSession>({
  conflict: false,
  setConflict: () => undefined,
  reload: () => undefined,
});

/** The frame of one editor: a labelled group, its error line and the buttons. */
function EditorFrame({
  kind,
  onSave,
  onClose,
  pending,
  error,
  submitLabel = 'Save',
  children,
}: {
  kind: EditorKey;
  onSave?: (() => void) | undefined;
  onClose: () => void;
  pending?: boolean | undefined;
  error?: string | undefined;
  submitLabel?: string;
  children: ReactNode;
}) {
  const session = use(EditorSessionContext);
  const submit = (event: SubmitEvent): void => {
    event.preventDefault();
    onSave?.();
  };
  return (
    <form
      role="group"
      aria-label={`${TITLE[kind]} editor`}
      onSubmit={submit}
      noValidate
      className="mt-1 flex flex-col gap-3 rounded-md border border-line bg-bg px-3 py-3"
    >
      {children}
      <ErrorLine message={error} />
      {session.conflict ? (
        <div>
          <Button type="button" size="sm" onClick={session.reload}>
            Reload latest
          </Button>
        </div>
      ) : null}
      <div className="flex flex-wrap gap-2">
        {onSave ? (
          <Button type="submit" variant="primary" size="sm" disabled={pending}>
            {submitLabel}
          </Button>
        ) : null}
        <Button type="button" variant="ghost" size="sm" onClick={onClose}>
          {onSave ? 'Cancel' : 'Done'}
        </Button>
      </div>
    </form>
  );
}

const isConflict = (error: unknown): boolean => {
  const e = toApiError(error);
  return e.kind === 'version_conflict' || e.status === 412;
};

/** A merge patch of the draft; closes the editor when it is accepted. */
function useDraftPatch(e: Experiment, onClose: () => void) {
  const [problem, setProblem] = useState<string | undefined>();
  const session = use(EditorSessionContext);
  const mutation = useMutation({
    mutationFn: (body: UpdateBody) => patchExperiment(e.key, body, e.version),
    onSuccess: onClose,
    onError: (error) => {
      session.setConflict(isConflict(error));
      setProblem(errorText(error));
    },
  });
  return {
    problem,
    setProblem,
    pending: mutation.isPending,
    save: (body: UpdateBody): void => {
      setProblem(undefined);
      mutation.mutate(body);
    },
  };
}

interface EditorProps {
  e: Experiment;
  onClose: () => void;
}

function HypothesisEditor({ e, onClose }: EditorProps) {
  const [text, setText] = useState(e.hypothesis);
  const patch = useDraftPatch(e, onClose);
  return (
    <EditorFrame
      kind="hypothesis"
      onClose={onClose}
      pending={patch.pending}
      error={patch.problem}
      onSave={() => {
        patch.save({ hypothesis: text.trim() });
      }}
    >
      <Field label="Hypothesis" hint="Write it as: if … then … because …">
        {(id) => (
          <Textarea
            id={id}
            rows={3}
            value={text}
            onChange={(ev) => {
              setText(ev.target.value);
            }}
          />
        )}
      </Field>
    </EditorFrame>
  );
}

// ---- variants ----------------------------------------------------------------------------------

interface VariantRow {
  key: string;
  name: string;
  description: string;
  weight: string;
  flag: string;
}

const flagText = (v: unknown): string =>
  v === undefined || v === null ? '' : typeof v === 'string' ? v : JSON.stringify(v);

/** A flag value as typed: JSON when it parses (`true`, `12`, `{...}`), else the text. */
export function parseFlagValue(text: string): unknown {
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return text;
  }
}

function VariantsEditor({ e, onClose }: EditorProps) {
  const [rows, setRows] = useState<VariantRow[]>(
    e.variants.map((v) => ({
      key: v.key,
      name: v.name,
      description: v.description,
      weight: String(Math.round(v.weight * 10000) / 100),
      flag: flagText(v.flag_value),
    })),
  );
  const patch = useDraftPatch(e, onClose);
  const set = (key: string, change: Partial<VariantRow>): void => {
    setRows((all) => all.map((r) => (r.key === key ? { ...r, ...change } : r)));
  };

  const save = (): void => {
    if (rows.some((r) => r.name.trim() === '')) {
      patch.setProblem('Name every variant.');
      return;
    }
    const weights = rows.map((r) => decimal(r.weight));
    if (weights.some((w) => w === undefined || w <= 0)) {
      patch.setProblem('Every variant needs a weight above 0%.');
      return;
    }
    const total = weights.reduce<number>((n, w) => n + (w ?? 0), 0);
    if (Math.abs(total - 100) > 1e-6) {
      patch.setProblem('The weights must add up to 100%.');
      return;
    }
    const variants: NewVariant[] = rows.map((r, i) => ({
      key: r.key,
      name: r.name.trim(),
      description: r.description.trim(),
      weight: (weights[i] ?? 0) / 100,
    }));
    const values = Object.fromEntries(
      rows.filter((r) => r.flag.trim() !== '').map((r) => [r.key, parseFlagValue(r.flag.trim())]),
    );
    patch.save({
      variants,
      ...(Object.keys(values).length > 0 ? { flag_values: values } : {}),
    });
  };

  return (
    <EditorFrame
      kind="variants"
      onClose={onClose}
      pending={patch.pending}
      error={patch.problem}
      onSave={save}
    >
      <p className="text-[12.5px] text-fg-3">
        Two to four variants. A is the control. The weights are the traffic split and add up to
        100%.
      </p>
      {rows.map((r) => (
        <div
          key={r.key}
          className="grid grid-cols-[1fr_2fr_70px_1fr_auto] items-end gap-2 max-[760px]:grid-cols-1"
        >
          <Field label={`Variant ${r.key} name`}>
            {(id) => (
              <Input
                id={id}
                value={r.name}
                onChange={(ev) => {
                  set(r.key, { name: ev.target.value });
                }}
              />
            )}
          </Field>
          <Field label={`Variant ${r.key} description`}>
            {(id) => (
              <Input
                id={id}
                value={r.description}
                onChange={(ev) => {
                  set(r.key, { description: ev.target.value });
                }}
              />
            )}
          </Field>
          <Field label={`Variant ${r.key} weight (%)`}>
            {(id) => (
              <Input
                id={id}
                inputMode="decimal"
                value={r.weight}
                onChange={(ev) => {
                  set(r.key, { weight: ev.target.value });
                }}
              />
            )}
          </Field>
          <Field label={`Variant ${r.key} flag value`}>
            {(id) => (
              <Input
                id={id}
                value={r.flag}
                placeholder="true"
                onChange={(ev) => {
                  set(r.key, { flag: ev.target.value });
                }}
              />
            )}
          </Field>
          {r.key !== 'A' && rows.length > 2 ? (
            <Button
              type="button"
              size="sm"
              variant="ghost"
              aria-label={`Remove variant ${r.key}`}
              onClick={() => {
                setRows((all) => all.filter((x) => x.key !== r.key));
              }}
            >
              Remove
            </Button>
          ) : (
            <span />
          )}
        </div>
      ))}
      {rows.length < 4 ? (
        <div>
          <Button
            type="button"
            size="sm"
            onClick={() => {
              const key = String.fromCharCode(
                65 + Math.max(...rows.map((r) => r.key.charCodeAt(0) - 65)) + 1,
              );
              setRows((all) => [
                ...all,
                { key, name: `Variant ${key}`, description: '', weight: '', flag: '' },
              ]);
            }}
          >
            Add variant
          </Button>
        </div>
      ) : null}
    </EditorFrame>
  );
}

// ---- metrics -----------------------------------------------------------------------------------

interface Guardrail {
  key: string;
  margin: string;
}

function MetricsEditor({ e, onClose }: EditorProps) {
  const catalog = useQuery(catalogMetricsQuery());
  const [primary, setPrimary] = useState(
    e.metrics.find((m) => m.role === 'primary' && m.key)?.key ?? '',
  );
  const [guardrails, setGuardrails] = useState<Guardrail[]>(
    e.metrics
      .filter((m) => m.role === 'guardrail' && m.key)
      .map((m) => ({
        key: m.key ?? '',
        margin: m.ni_margin == null ? '' : String(Math.round(m.ni_margin * 10000) / 100),
      })),
  );
  const [secondary, setSecondary] = useState<string[]>(
    e.metrics.filter((m) => m.role === 'secondary' && m.key).map((m) => m.key ?? ''),
  );
  const patch = useDraftPatch(e, onClose);

  if (catalog.isError)
    return (
      <EditorFrame kind="metrics" onClose={onClose}>
        <p role="alert" className="text-bad-ink">
          The metric catalog could not be loaded.
        </p>
      </EditorFrame>
    );
  if (!catalog.data)
    return (
      <EditorFrame kind="metrics" onClose={onClose}>
        <p role="status" className="text-fg-3">
          Loading the metric catalog
        </p>
      </EditorFrame>
    );

  // The catalog, plus a metric the draft already carries that the catalog no longer lists.
  const options = [
    ...catalog.data.items.map((m) => ({ key: m.key, name: m.name, version: m.current_version })),
    ...e.metrics
      .filter((m) => m.key && !catalog.data.items.some((c) => c.key === m.key))
      .map((m) => ({ key: m.key ?? '', name: m.name, version: m.version ?? 1 })),
  ];
  const versionOf = (key: string): number => options.find((o) => o.key === key)?.version ?? 1;
  const chosen = [primary, ...guardrails.map((g) => g.key)].filter((k) => k !== '');

  const save = (): void => {
    if (new Set(chosen).size !== chosen.length) {
      patch.setProblem('Use each metric once: as the primary, a guardrail or a secondary.');
      return;
    }
    const metrics: NewMetric[] = [];
    if (primary !== '')
      metrics.push({ key: primary, version: versionOf(primary), role: 'primary' });
    for (const g of guardrails) {
      if (g.key === '') continue;
      const margin = decimal(g.margin);
      if (g.margin.trim() !== '' && (margin === undefined || margin < 0 || margin >= 100)) {
        patch.setProblem('A guardrail margin is from 0% to under 100%.');
        return;
      }
      metrics.push({
        key: g.key,
        version: versionOf(g.key),
        role: 'guardrail',
        ...(margin === undefined ? {} : { ni_margin: margin / 100 }),
      });
    }
    for (const k of secondary.filter((s) => !chosen.includes(s)))
      metrics.push({ key: k, version: versionOf(k), role: 'secondary' });
    // Free-text metrics (manual results) have no catalog entry: keep them as they are.
    for (const m of e.metrics.filter((x) => x.key == null))
      metrics.push({ name: m.name, role: m.role });
    patch.save({ metrics });
  };

  return (
    <EditorFrame
      kind="metrics"
      onClose={onClose}
      pending={patch.pending}
      error={patch.problem}
      onSave={save}
    >
      <Field label="Primary metric" hint="The one number that decides the test.">
        {(id) => (
          <select
            id={id}
            className={SELECT_CLASS}
            value={primary}
            onChange={(ev) => {
              setPrimary(ev.target.value);
            }}
          >
            <option value="">Choose a metric…</option>
            {options.map((o) => (
              <option key={o.key} value={o.key}>
                {o.name}
              </option>
            ))}
          </select>
        )}
      </Field>
      {guardrails.map((g, i) => (
        <div
          key={i}
          className="grid grid-cols-[2fr_1fr_auto] items-end gap-2 max-[640px]:grid-cols-1"
        >
          <Field label={`Guardrail ${String(i + 1)}`}>
            {(id) => (
              <select
                id={id}
                className={SELECT_CLASS}
                value={g.key}
                onChange={(ev) => {
                  setGuardrails((all) =>
                    all.map((x, n) => (n === i ? { ...x, key: ev.target.value } : x)),
                  );
                }}
              >
                <option value="">Choose a metric…</option>
                {options.map((o) => (
                  <option key={o.key} value={o.key}>
                    {o.name}
                  </option>
                ))}
              </select>
            )}
          </Field>
          <Field label={`Guardrail ${String(i + 1)} margin (%)`} hint="Blank: the default, 2%.">
            {(id) => (
              <Input
                id={id}
                inputMode="decimal"
                value={g.margin}
                onChange={(ev) => {
                  setGuardrails((all) =>
                    all.map((x, n) => (n === i ? { ...x, margin: ev.target.value } : x)),
                  );
                }}
              />
            )}
          </Field>
          <Button
            type="button"
            size="sm"
            variant="ghost"
            aria-label={`Remove guardrail ${String(i + 1)}`}
            onClick={() => {
              setGuardrails((all) => all.filter((_, n) => n !== i));
            }}
          >
            Remove
          </Button>
        </div>
      ))}
      {guardrails.length < 2 ? (
        <div>
          <Button
            type="button"
            size="sm"
            onClick={() => {
              setGuardrails((all) => [...all, { key: '', margin: '' }]);
            }}
          >
            Add guardrail
          </Button>
        </div>
      ) : null}
      <fieldset className="m-0 flex flex-col gap-1.5 border-0 p-0">
        <legend className="mb-1 text-sm font-medium text-fg-2">Secondary metrics</legend>
        {options
          .filter((o) => !chosen.includes(o.key))
          .map((o) => (
            <CheckRow
              key={o.key}
              label={o.name}
              checked={secondary.includes(o.key)}
              onChange={(on) => {
                setSecondary((all) => (on ? [...all, o.key] : all.filter((k) => k !== o.key)));
              }}
            />
          ))}
      </fieldset>
    </EditorFrame>
  );
}

// ---- plan, flag, QA, dependencies, overlap, A/A, price, audience --------------------------------

function PlanEditor({ e, onClose }: EditorProps) {
  // The primary catalog metric (at its pinned version) and the saved audience feed the planner.
  const primary = e.metrics.find((m) => m.role === 'primary' && m.key && m.version != null);
  const property = e.property?.slug ?? '';
  const audiences = useQuery({
    ...audiencesQuery(property),
    enabled: property !== '' && e.audience_id != null,
  });
  const audience = audiences.data?.items.find((a) => a.id === e.audience_id)?.name;
  return (
    <EditorFrame kind="plan" onClose={onClose}>
      <p className="text-[12.5px] text-fg-3">
        The calculator writes the sample size and the end date to this draft.
      </p>
      <PowerCalculator
        experiment={e.key}
        arms={e.variants.length}
        weights={e.variants.map((v) => v.weight)}
        metric={
          primary?.key && primary.version != null
            ? { key: primary.key, version: primary.version }
            : undefined
        }
        audience={audience}
        buttonLabel="Calculate and save plan"
      />
    </EditorFrame>
  );
}

const NEW_FLAG = '__new';

function FlagEditor({ e, onClose }: EditorProps) {
  const flags = useQuery(flagsQuery());
  const [choice, setChoice] = useState(e.flag ?? '');
  const [slug, setSlug] = useState('');
  const patch = useDraftPatch(e, onClose);
  if (!flags.data)
    return (
      <EditorFrame kind="flag" onClose={onClose}>
        <p
          role={flags.isError ? 'alert' : 'status'}
          className={flags.isError ? 'text-bad-ink' : 'text-fg-3'}
        >
          {flags.isError ? 'The flags could not be loaded.' : 'Loading the flags'}
        </p>
      </EditorFrame>
    );
  const save = (): void => {
    if (choice === '') {
      patch.setProblem('Choose a flag, or create one.');
      return;
    }
    if (choice === NEW_FLAG) {
      if (!/^[a-z0-9][a-z0-9-]{1,63}$/.test(slug.trim())) {
        patch.setProblem('A flag key is lower-case letters, digits and hyphens.');
        return;
      }
      patch.save({ new_flag: { key: slug.trim(), flag_type: 'boolean', default_value: false } });
      return;
    }
    patch.save({ flag: choice });
  };
  return (
    <EditorFrame
      kind="flag"
      onClose={onClose}
      pending={patch.pending}
      error={patch.problem}
      onSave={save}
    >
      <Field
        label="Flag"
        hint="The flag delivers the variants to users. Binding another one clears the variants' flag values."
      >
        {(id) => (
          <select
            id={id}
            className={SELECT_CLASS}
            value={choice}
            onChange={(ev) => {
              setChoice(ev.target.value);
            }}
          >
            <option value="">Choose a flag…</option>
            {flags.data.items.map((f) => (
              <option key={f.key} value={f.key}>
                {`${f.key} · ${f.slug}`}
              </option>
            ))}
            <option value={NEW_FLAG}>Create a new flag…</option>
          </select>
        )}
      </Field>
      {choice === NEW_FLAG ? (
        <Field
          label="New flag key"
          hint="Lower-case letters, digits and hyphens, such as trial-length-30."
        >
          {(id) => (
            <Input
              id={id}
              value={slug}
              onChange={(ev) => {
                setSlug(ev.target.value);
              }}
            />
          )}
        </Field>
      ) : null}
    </EditorFrame>
  );
}

function QaEditor({ e, onClose }: EditorProps) {
  const queryClient = useQueryClient();
  const [problem, setProblem] = useState<string | undefined>();
  const session = use(EditorSessionContext);
  const mark = useMutation({
    // A click during the refetch after another save carries the old version and gets a 412. The
    // mark is "set to this value", so it is safe to read the fresh test and send it once more.
    mutationFn: async (v: { key: string; checked: boolean }) => {
      const body = { variant_key: v.key, checked: v.checked };
      try {
        return await qaCheck(e.key, body, e.version);
      } catch (error) {
        if (!isConflict(error)) throw error;
        const fresh = await queryClient.query({ ...experimentQuery(e.key), staleTime: 0 });
        return qaCheck(e.key, body, fresh.version);
      }
    },
    onError: (error) => {
      session.setConflict(isConflict(error));
      setProblem(errorText(error));
    },
  });
  return (
    <EditorFrame kind="qa" onClose={onClose} error={problem}>
      <p className="text-[12.5px] text-fg-3">
        Open each variant through its preview link, look at it, then mark it checked.
      </p>
      {e.variants.map((v) => (
        <div key={v.key} className="flex flex-wrap items-center gap-3 text-md">
          <CheckRow
            label={`Variant ${v.key} checked`}
            checked={Boolean(v.qa_checked_at)}
            disabled={mark.isPending}
            onChange={(on) => {
              setProblem(undefined);
              mark.mutate({ key: v.key, checked: on });
            }}
          />
          <span className="text-fg-3">{v.name}</span>
          {v.preview_url ? (
            <a
              href={v.preview_url}
              target="_blank"
              rel="noreferrer"
              className="text-accent underline"
            >
              {`Preview ${v.key}`}
            </a>
          ) : (
            <span className="text-xs text-fg-3">No preview link yet</span>
          )}
        </div>
      ))}
    </EditorFrame>
  );
}

function DependenciesEditor({ e, onClose }: EditorProps) {
  const list = useExperimentList('all');
  const [after, setAfter] = useState<string[]>(e.starts_after);
  const [start, setStart] = useState(e.start_at ? e.start_at.slice(0, 10) : '');
  const patch = useDraftPatch(e, onClose);
  return (
    <EditorFrame
      kind="dependencies"
      onClose={onClose}
      pending={patch.pending}
      error={patch.problem}
      onSave={() => {
        if (start !== '' && !/^\d{4}-\d{2}-\d{2}$/.test(start)) {
          patch.setProblem('Pick the start date.');
          return;
        }
        patch.save({
          starts_after: after,
          ...(start === '' ? {} : { start_at: `${start}T00:00:00Z` }),
        });
      }}
    >
      <fieldset className="m-0 flex flex-col gap-1.5 border-0 p-0">
        <legend className="mb-1 text-sm font-medium text-fg-2">Starts after</legend>
        {list.rows
          .filter((x) => x.key !== e.key && x.status !== 'archived')
          .map((x) => (
            <CheckRow
              key={x.key}
              label={`${x.key} · ${x.title}`}
              checked={after.includes(x.key)}
              onChange={(on) => {
                setAfter((all) => (on ? [...all, x.key] : all.filter((k) => k !== x.key)));
              }}
            />
          ))}
        {list.hasNextPage ? (
          <Button type="button" onClick={list.loadMore} disabled={list.isFetchingNextPage}>
            Load more tests
          </Button>
        ) : null}
      </fieldset>
      <Field
        label="Scheduled start"
        hint="The test starts by itself once what it waits for has concluded."
      >
        {(id) => (
          <Input
            id={id}
            type="date"
            value={start}
            onChange={(ev) => {
              setStart(ev.target.value);
            }}
          />
        )}
      </Field>
    </EditorFrame>
  );
}

function OverlapEditor({ e, detail, onClose }: EditorProps & { detail: string }) {
  const [ok, setOk] = useState(e.overlap_ok);
  const patch = useDraftPatch(e, onClose);
  return (
    <EditorFrame
      kind="overlap"
      onClose={onClose}
      pending={patch.pending}
      error={patch.problem}
      onSave={() => {
        patch.save({ overlap_ok: ok });
      }}
    >
      {detail ? <p className="text-[12.5px] text-fg-3">{detail}</p> : null}
      <CheckRow
        label="Overlap is OK: let this test run next to the others on the same property and surface"
        checked={ok}
        onChange={setOk}
      />
    </EditorFrame>
  );
}

function AaEditor({ e, onClose }: EditorProps) {
  const slug = e.property?.slug;
  const aa = useQuery({ ...propertyAaQuery(slug ?? ''), enabled: slug !== undefined });
  const [reason, setReason] = useState('');
  const [problem, setProblem] = useState<string | undefined>();
  const waive = useMutation({
    mutationFn: (why: string) => setPropertyAa(slug ?? '', { status: 'waived', reason: why }),
    onSuccess: onClose,
    onError: (error) => {
      setProblem(errorText(error));
    },
  });
  if (slug === undefined)
    return (
      <EditorFrame kind="aa" onClose={onClose}>
        <p className="text-md text-fg-2">
          Choose the analytics property first, in Audience and coverage.
        </p>
      </EditorFrame>
    );
  const passed = aa.data?.status === 'passed';
  return (
    <EditorFrame
      kind="aa"
      onClose={onClose}
      pending={waive.isPending}
      error={problem}
      submitLabel="Waive A/A test"
      {...(passed
        ? {}
        : {
            onSave: () => {
              if (reason.trim() === '') {
                setProblem('A waiver needs a reason.');
                return;
              }
              setProblem(undefined);
              waive.mutate(reason.trim());
            },
          })}
    >
      <p className="text-md text-fg-2">
        {passed
          ? `${slug} passed an A/A test.`
          : `${slug} has no passed A/A test. Run one, or waive it with a reason: the reason is kept on the property.`}
      </p>
      {passed ? null : (
        <Field label="Reason">
          {(id) => (
            <Textarea
              id={id}
              rows={2}
              value={reason}
              onChange={(ev) => {
                setReason(ev.target.value);
              }}
            />
          )}
        </Field>
      )}
    </EditorFrame>
  );
}

function PriceEditor({ e, onClose }: EditorProps) {
  const [on, setOn] = useState(e.price_change);
  const patch = useDraftPatch(e, onClose);
  return (
    <EditorFrame
      kind="price"
      onClose={onClose}
      pending={patch.pending}
      error={patch.problem}
      onSave={() => {
        patch.save({ price_change: on });
      }}
    >
      <CheckRow label="This test changes prices" checked={on} onChange={setOn} />
      <p className="text-[12.5px] text-fg-3">
        A price test needs a reviewer's sign-off before it can launch.
      </p>
    </EditorFrame>
  );
}

function PriceSignoffEditor({ e, onClose }: EditorProps) {
  const user = useCurrentUser();
  const patch = useDraftPatch(e, onClose);
  const reviewer = user.role !== 'guest';
  const signed = Boolean(e.price_signoff_at);
  return (
    <EditorFrame
      kind="price_signoff"
      onClose={onClose}
      pending={patch.pending}
      error={patch.problem}
      submitLabel="Sign off the price change"
      {...(reviewer && !signed
        ? {
            onSave: () => {
              patch.save({ price_signoff: true });
            },
          }
        : {})}
    >
      <p className="text-md text-fg-2">
        {signed
          ? 'A reviewer signed off the price change.'
          : reviewer
            ? 'Sign off the price change if you are a reviewer; the server checks.'
            : 'A reviewer has to sign off the price change.'}
      </p>
    </EditorFrame>
  );
}

function AudienceEditor({ e, onClose }: EditorProps) {
  const properties = useQuery(propertiesQuery());
  const [property, setProperty] = useState(e.property?.slug ?? '');
  const [audience, setAudience] = useState(e.audience_id == null ? '' : e.audience_id);
  const [coverage, setCoverage] = useState(String(Math.round(e.coverage * 10000) / 100));
  const audiences = useQuery({ ...audiencesQuery(property), enabled: property !== '' });
  const patch = useDraftPatch(e, onClose);
  const save = (): void => {
    const c = decimal(coverage);
    if (c === undefined || c <= 0 || c > 100) {
      patch.setProblem('Coverage is above 0% and up to 100%.');
      return;
    }
    const before = e.property?.slug ?? '';
    const was = e.audience_id == null ? '' : e.audience_id;
    patch.save({
      coverage: c / 100,
      ...(property !== before && property !== '' ? { property } : {}),
      ...(audience !== was ? { audience_id: audience === '' ? null : audience } : {}),
    });
  };
  return (
    <EditorFrame
      kind="audience"
      onClose={onClose}
      pending={patch.pending}
      error={patch.problem}
      onSave={save}
    >
      <div className="grid grid-cols-2 gap-3 max-[640px]:grid-cols-1">
        <Field label="Coverage (%)" hint="The share of eligible traffic that enters the test.">
          {(id) => (
            <Input
              id={id}
              inputMode="decimal"
              value={coverage}
              onChange={(ev) => {
                setCoverage(ev.target.value);
              }}
            />
          )}
        </Field>
        {properties.data ? (
          <Field label="Property">
            {(id) => (
              <select
                id={id}
                className={SELECT_CLASS}
                value={property}
                onChange={(ev) => {
                  setProperty(ev.target.value);
                  setAudience('');
                }}
              >
                <option value="">Choose a property…</option>
                {properties.data.items.map((p) => (
                  <option key={p.slug} value={p.slug}>
                    {p.name}
                  </option>
                ))}
              </select>
            )}
          </Field>
        ) : null}
      </div>
      {property !== '' ? (
        <Field label="Audience" hint="A saved audience of this property narrows who is eligible.">
          {(id) => (
            <select
              id={id}
              className={SELECT_CLASS}
              value={audience}
              onChange={(ev) => {
                setAudience(ev.target.value);
              }}
            >
              <option value="">Everyone on the property</option>
              {(audiences.data?.items ?? []).map((a) => (
                <option key={a.id} value={a.id}>
                  {a.name}
                </option>
              ))}
            </select>
          )}
        </Field>
      ) : null}
    </EditorFrame>
  );
}

/** The editor of `kind` for the draft `e`. `detail` is the checklist item's own sentence. */
export function DraftEditor({
  kind,
  e,
  detail,
  onClose,
}: {
  kind: EditorKey;
  e: Experiment;
  detail: string;
  onClose: () => void;
}) {
  // The editor works on the experiment as it was when it opened; only *Reload latest* moves it.
  const [loaded, setLoaded] = useState(e);
  const [generation, setGeneration] = useState(0);
  const [conflict, setConflict] = useState(false);
  const session: EditorSession = {
    conflict,
    setConflict,
    reload: () => {
      setLoaded(e);
      setConflict(false);
      setGeneration((g) => g + 1);
    },
  };
  return (
    <EditorSessionContext value={session}>
      <EditorBody
        key={generation}
        kind={kind}
        // The commands (QA mark, price sign-off) hold no typed values: they follow the live test.
        e={kind === 'qa' || kind === 'price_signoff' ? e : loaded}
        detail={detail}
        onClose={onClose}
      />
    </EditorSessionContext>
  );
}

function EditorBody({
  kind,
  e,
  detail,
  onClose,
}: {
  kind: EditorKey;
  e: Experiment;
  detail: string;
  onClose: () => void;
}) {
  switch (kind) {
    case 'hypothesis':
      return <HypothesisEditor e={e} onClose={onClose} />;
    case 'variants':
      return <VariantsEditor e={e} onClose={onClose} />;
    case 'metrics':
      return <MetricsEditor e={e} onClose={onClose} />;
    case 'plan':
      return <PlanEditor e={e} onClose={onClose} />;
    case 'flag':
      return <FlagEditor e={e} onClose={onClose} />;
    case 'qa':
      return <QaEditor e={e} onClose={onClose} />;
    case 'dependencies':
      return <DependenciesEditor e={e} onClose={onClose} />;
    case 'overlap':
      return <OverlapEditor e={e} detail={detail} onClose={onClose} />;
    case 'aa':
      return <AaEditor e={e} onClose={onClose} />;
    case 'price_signoff':
      return <PriceSignoffEditor e={e} onClose={onClose} />;
    case 'audience':
      return <AudienceEditor e={e} onClose={onClose} />;
    case 'price':
      return <PriceEditor e={e} onClose={onClose} />;
  }
}
