import { Button } from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { notify, useCurrentProject, usePluginEnabled } from '@/shell/sdk';
import { fieldsQuery, pipelineQuery, pipelinesQuery } from '../api';
import { useProjectCurrency } from '../use-project-currency';
import {
  catalogFailure,
  catalogPricesQuery,
  pricingProblem,
  savePricing,
  stageHintsQuery,
  type PricingProblem,
  type PricingRule,
} from '../pricing-api';
import { CurrencyPanel } from './CurrencyPanel';
import { LinkDeals } from './LinkDeals';
import { OfferTable } from './OfferTable';
import { SavePreview, usePreview } from './SavePreview';
import { SettingsPanel, type FieldOption } from './SettingsPanel';
import { StageProbabilities } from './StageProbabilities';
import { revenueSourcesQuery } from './sources';

/** The rule of a pipeline that has none yet: manual, so nothing is priced from Stripe. */
const NO_RULE: PricingRule = { mode: 'manual', unit_label: 'unit', unit_label_plural: 'units' };

/** A number field whose options say it holds whole numbers (the backend refuses any other counted field). */
const isIntegerField = (f: { type: string; options: unknown }): boolean =>
  f.type === 'number' &&
  typeof f.options === 'object' &&
  f.options !== null &&
  (f.options as { integer?: unknown }).integer === true;

/** The edited rule and the version it was started from, captured together (plan D4). */
interface Draft {
  rule: PricingRule;
  base: number;
}

/**
 * Admin > CRM pricing (ADR-0111, CRM-FR-39 to CRM-FR-50; `adminCrmBody` of `mockup/crm-pricing.js`).
 * The admin picks where prices come from, which Stripe products and prices the pipeline offers, the
 * counted field and unit wording, and the win probability of each open stage, and sees what saving
 * would change before saving. The edits are a local draft seeded from `Pipeline.pricing`; Save sends
 * the whole replacement rule with `If-Match` of the version the draft started from. While the draft
 * is dirty that version is kept across refreshes, so a rule someone else saved meanwhile answers
 * `412`: the screen says so, keeps the draft and never resubmits by itself; "Reload their version"
 * drops the draft after a confirmation. A `422` shows the server's messages inline and keeps the
 * draft. The catalog failing (`503`) leaves the rest of the screen working.
 */
export function PricingSection() {
  const queryClient = useQueryClient();
  // Revenue owns the catalog and the sources (PL7): while it is not enabled nothing is requested.
  const revenue = usePluginEnabled('revenue');
  const project = useCurrentProject()?.slug;
  const pipelines = useQuery(pipelinesQuery());
  const currency = useProjectCurrency();
  // The pipeline the admin picked, else the first of the project (a select shows only for several).
  const [chosen, setChosen] = useState<string>();
  const slug =
    (pipelines.data ?? []).find((p) => p.slug === chosen)?.slug ?? pipelines.data?.[0]?.slug;
  const pipeline = useQuery({ ...pipelineQuery(slug), enabled: slug !== undefined });
  const catalog = useQuery({
    // In the project's currency (CRM-FR-44, CP3a): the catalog's default is each price's own.
    ...catalogPricesQuery({
      currency,
      include_inactive: true,
      include_one_time: true,
    }),
    enabled: pipeline.data !== undefined && revenue,
    retry: false,
  });
  const hints = useQuery({ ...stageHintsQuery(slug), enabled: slug !== undefined, retry: false });
  // Company and deal fields both: the counted field is either's integer field (CRM-FR-47).
  const fields = useQuery(fieldsQuery());
  const sources = useQuery({ ...revenueSourcesQuery(), enabled: revenue, retry: false });
  const [draft, setDraft] = useState<Draft | null>(null);
  const [problem, setProblem] = useState<PricingProblem>();
  const [reloading, setReloading] = useState(false);

  // The draft belongs to one pipeline of one project (M8): a switch drops it, so an unsaved rule
  // is never sent to another project's pipeline.
  const scope = `${project ?? ''}/${slug ?? ''}`;
  const [draftScope, setDraftScope] = useState(scope);
  if (draftScope !== scope) {
    setDraftScope(scope);
    setDraft(null);
    setProblem(undefined);
    setReloading(false);
    if (draftScope.split('/')[0] !== project) setChosen(undefined);
  }

  const saved = slug === undefined ? undefined : pipeline.data;
  const rule = draft?.rule ?? saved?.pricing ?? NO_RULE;
  const preview = usePreview(saved === undefined ? undefined : rule, slug, currency);

  const save = useMutation({
    mutationFn: (next: Draft) => savePricing(next.rule, next.base, slug),
    onSuccess: (updated) => {
      queryClient.setQueryData(pipelineQuery(slug).queryKey, updated);
      setDraft(null);
      setProblem(undefined);
      setReloading(false);
      notify({ title: 'Pricing saved' });
    },
    onError: (error) => {
      setProblem(pricingProblem(error));
    },
  });

  if (pipelines.isPending || (slug !== undefined && pipeline.isPending))
    return (
      <p role="status" className="text-sm text-fg-3">
        Loading the pricing rule…
      </p>
    );
  if (!saved)
    return (
      <div role="alert" className="flex flex-col items-start gap-2 text-sm text-bad-ink">
        Could not load the pricing rule.
        <Button
          size="sm"
          onClick={() => {
            void pipelines.refetch();
            void pipeline.refetch();
          }}
        >
          Try again
        </Button>
      </div>
    );

  const edit = (change: (r: PricingRule) => PricingRule) => {
    // The request in flight carries the draft as it was; an edit now would be cleared by its
    // success without ever being saved, so the draft is frozen until the answer comes.
    if (save.isPending) return;
    setDraft((prev) => ({
      rule: change(prev?.rule ?? saved.pricing ?? NO_RULE),
      base: prev?.base ?? saved.version,
    }));
    // A conflict stays until the draft is reloaded or discarded; other problems are about the old draft.
    setProblem((p) => (p?.kind === 'conflict' ? p : undefined));
  };
  const failure = catalog.isError ? catalogFailure(catalog.error) : undefined;
  const prices = catalog.data ?? [];
  const stripe = rule.mode === 'stripe';
  const savedRule = saved.pricing ?? NO_RULE;
  const blank = rule.unit_label.trim() === '' || rule.unit_label_plural.trim() === '';
  const errors = blank ? ['Give the counted unit a name.'] : [];

  const options: FieldOption[] = (fields.data ?? [])
    .filter(
      (f): f is typeof f & { entity: 'company' | 'deal' } =>
        (f.entity === 'company' || f.entity === 'deal') && isIntegerField(f),
    )
    .map((f) => ({
      entity: f.entity,
      key: f.key,
      label: f.entity === 'deal' ? `${f.label} (deal)` : f.label,
    }));
  const counted = rule.counted_field;
  if (counted && !options.some((o) => o.entity === counted.entity && o.key === counted.key))
    options.push({ entity: counted.entity, key: counted.key, label: counted.key });

  return (
    <section aria-label="CRM pricing" className="flex flex-col gap-4">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="flex flex-col gap-1">
          <h2 className="text-xl font-semibold">CRM</h2>
          <p className="max-w-prose text-md text-fg-2">
            The project&apos;s currency, where the pipeline&apos;s prices come from, what a deal can
            be priced at and the win probability of each stage.
          </p>
        </div>
        {draft ? (
          <div className="flex gap-2">
            <Button
              disabled={save.isPending}
              onClick={() => {
                setDraft(null);
                setProblem(undefined);
                notify({ title: 'Changes discarded' });
              }}
            >
              Discard
            </Button>
            <Button
              variant="primary"
              disabled={save.isPending || blank}
              onClick={() => {
                save.mutate(draft);
              }}
            >
              Save pricing
            </Button>
          </div>
        ) : null}
      </div>

      <CurrencyPanel />

      {(pipelines.data ?? []).length > 1 ? (
        <select
          aria-label="Pipeline"
          className="h-control w-auto min-w-0 self-start rounded-sm border border-line-control bg-surface px-2 text-md text-fg"
          value={slug}
          onChange={(e) => {
            setChosen(e.target.value);
          }}
        >
          {(pipelines.data ?? []).map((p) => (
            <option key={p.slug} value={p.slug}>
              {p.name}
            </option>
          ))}
        </select>
      ) : null}

      {problem?.kind === 'conflict' ? (
        <div
          role="alert"
          className="flex flex-wrap items-center gap-2 rounded-lg border border-bad px-3 py-2 text-sm text-bad-ink"
        >
          <span className="min-w-0 flex-1">
            Someone else changed this rule. Your changes are kept here and were not saved.
          </span>
          {reloading ? (
            <>
              <span>Discard your changes and load their version?</span>
              <Button
                size="sm"
                onClick={() => {
                  setDraft(null);
                  setProblem(undefined);
                  setReloading(false);
                  void pipeline.refetch();
                }}
              >
                Discard and reload
              </Button>
              <Button
                size="sm"
                onClick={() => {
                  setReloading(false);
                }}
              >
                Keep my changes
              </Button>
            </>
          ) : (
            <Button
              size="sm"
              onClick={() => {
                setReloading(true);
              }}
            >
              Reload their version
            </Button>
          )}
        </div>
      ) : problem ? (
        <div
          role="alert"
          className="flex flex-col gap-1 rounded-lg border border-bad px-3 py-2 text-sm text-bad-ink"
        >
          <span>Not saved:</span>
          {problem.messages.map((m) => (
            <span key={m}>{m}</span>
          ))}
        </div>
      ) : null}

      <SettingsPanel
        name={saved.name}
        rule={rule}
        source={
          (sources.data ?? []).find((s) => s.key === prices[0]?.source_key) ??
          (sources.data ?? [])[0]
        }
        revenue={revenue}
        catalog={failure ?? (catalog.isPending ? 'loading' : 'ok')}
        fields={options}
        onChange={(next) => {
          edit(() => next);
        }}
      />

      {stripe && !revenue ? (
        <p role="status" className="text-sm text-fg-3">
          Revenue is not enabled, so the offered prices are unavailable.
        </p>
      ) : stripe ? (
        failure !== undefined && failure !== 'no_source' ? (
          <div role="alert" className="flex flex-col items-start gap-2 text-sm text-bad-ink">
            Prices unavailable, try again
            <Button
              size="sm"
              onClick={() => {
                void catalog.refetch();
              }}
            >
              Try again
            </Button>
          </div>
        ) : failure === undefined && !catalog.isPending ? (
          <OfferTable
            prices={prices}
            rule={rule}
            currency={currency}
            onChange={(offer) => {
              edit((r) => ({ ...r, offer }));
            }}
          />
        ) : null
      ) : null}

      {stripe && revenue && failure === undefined && !catalog.isPending ? (
        <LinkDeals saved={savedRule} prices={prices} currency={currency} pipeline={slug} />
      ) : null}

      <StageProbabilities
        stages={saved.stages}
        rule={rule}
        hints={hints.data?.items ?? []}
        onChange={(stage, pct) => {
          edit((r) => ({ ...r, stage_probabilities: { ...r.stage_probabilities, [stage]: pct } }));
        }}
        onApply={(stage, pct) => {
          edit((r) => ({ ...r, stage_probabilities: { ...r.stage_probabilities, [stage]: pct } }));
          notify({
            title: `${saved.stages.find((s) => s.key === stage)?.name ?? stage} set to ${String(pct)} %; save to keep it`,
          });
        }}
      />

      <SavePreview state={preview} dirty={draft !== null} errors={errors} currency={currency} />
    </section>
  );
}
