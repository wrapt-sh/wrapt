import { Button, Icon, SegmentedControl } from '@wrapt/ui';
import { useQueries, useQuery } from '@tanstack/react-query';
import { useSearch } from '@tanstack/react-router';
import { Plus, Upload } from 'lucide-react';
import { useState } from 'react';
import { leadsQuery, measurementQuery, type LeadsParams } from '../api';
import { showsImport } from '../attendee-model';
import { useSearchPatch } from '../hooks/useSearchPatch';
import { coverageLabel, formatCount, NO_CONSENT_TEXT } from '../measure-model';
import { formatDay } from '../model';
import { campaignSearchSchema, leadModelOf, type CampaignSearch } from '../search-params';
import {
  LEAD_MODELS,
  type Campaign,
  type Lead,
  type LeadBasisKind,
  type LeadModel,
  type Measurement,
} from '../types';
import { AddLeadDialog } from './AddLeadDialog';
import { AliasesPanel } from './AliasesPanel';
import { AttendeeImportDialog } from './AttendeeImportDialog';
import { activeBases, isActive, modelLabel, personName, READ_ONLY_REASON } from './lead-parts';
import { LeadTable } from './LeadTable';
import { RetractDialog } from './RetractDialog';

const PAGE_SIZE = 25;

/** The pages of one lead list the person has loaded, oldest first; `loadMore` follows the cursor. */
function useLeadPages(campaignKey: string, params: LeadsParams) {
  const [cursors, setCursors] = useState<(string | undefined)[]>([undefined]);
  const pages = useQueries({
    queries: cursors.map((cursor) => leadsQuery(campaignKey, { ...params, cursor })),
  });
  const last = pages.at(-1);
  const next = last?.data?.next_cursor ?? null;
  return {
    leads: pages.flatMap((page) => page.data?.items ?? []),
    pending: pages[0]?.isPending ?? true,
    failed: pages.some((page) => page.isError),
    loadingMore: cursors.length > 1 && (last?.isPending ?? false),
    hasMore: next !== null,
    loadMore: () => {
      if (next !== null) setCursors((all) => [...all, next]);
    },
    retry: () => {
      for (const page of pages) if (page.isError) void page.refetch();
    },
  };
}

type Target = { lead: Lead; basis: LeadBasisKind };

function ListState({ pages, what }: { pages: ReturnType<typeof useLeadPages>; what: string }) {
  if (pages.pending)
    return (
      <p role="status" className="text-md text-fg-3">
        Loading {what}…
      </p>
    );
  if (pages.failed)
    return (
      <div role="alert" className="flex items-center gap-2 text-md text-bad-ink">
        Could not load {what}.
        <Button size="sm" onClick={pages.retry}>
          Try again
        </Button>
      </div>
    );
  return null;
}

function LoadMore({ pages }: { pages: ReturnType<typeof useLeadPages> }) {
  if (!pages.hasMore) return null;
  return (
    <div>
      <Button size="sm" disabled={pages.loadingMore} onClick={pages.loadMore}>
        {pages.loadingMore ? 'Loading…' : 'Load more'}
      </Button>
    </div>
  );
}

/** People counted in the chosen model, with a tracked touch. Mounted per model so paging resets. */
function ModelLeads({
  campaign,
  model,
  editable,
  onRetract,
}: {
  campaign: Campaign;
  model: LeadModel;
  editable: boolean;
  onRetract: (target: Target) => void;
}) {
  const pages = useLeadPages(campaign.key, { model, limit: PAGE_SIZE });
  const state = <ListState pages={pages} what="the leads" />;
  return (
    <div className="flex flex-col gap-2">
      {pages.pending || pages.failed ? (
        state
      ) : (
        <>
          <LeadTable
            label="Attributed leads"
            leads={pages.leads}
            mode="model"
            canRetract={editable}
            emptyText="No leads in this view yet."
            onRetract={(lead, basis) => {
              onRetract({ lead, basis });
            }}
          />
          <LoadMore pages={pages} />
        </>
      )}
    </div>
  );
}

/** The mockup's retracted bases as "Name (reason, day)". */
function corrections(leads: readonly Lead[]): string[] {
  return leads.flatMap((lead) =>
    lead.bases
      .filter((b) => !isActive(b))
      .map(
        (b) =>
          `${personName(lead)} (${b.retract_reason ?? 'no reason'}${
            typeof b.retracted_at === 'string' ? `, ${formatDay(b.retracted_at)}` : ''
          })`,
      ),
  );
}

/**
 * People linked by self-report, code, import or by hand, and the retractions: one read with
 * the retracted links included, split here. Not counted in Sourced, Influenced or Last non-direct.
 */
function AlsoLinked({
  campaign,
  editable,
  measurement,
  onRetract,
}: {
  campaign: Campaign;
  editable: boolean;
  measurement: Measurement | undefined;
  onRetract: (target: Target) => void;
}) {
  const pages = useLeadPages(campaign.key, { include_retracted: true, limit: PAGE_SIZE * 2 });
  const also = pages.leads.filter((lead) => activeBases(lead).some((b) => b.basis !== 'touch'));
  const fixes = corrections(pages.leads);
  const count = measurement?.views.also_linked ?? also.length;
  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-baseline gap-2">
        <h3 className="text-[13px] font-semibold">
          Also linked by self-report, code, import, manual
        </h3>
        <span className="flex-1" />
        <span className="text-[12px] text-fg-3">
          {formatCount(count)} {count === 1 ? 'person' : 'people'} · not counted in Sourced,
          Influenced or Last non-direct
        </span>
      </div>
      {pages.pending || pages.failed ? (
        <ListState pages={pages} what="the other links" />
      ) : (
        <>
          <LeadTable
            label="Also linked"
            leads={also}
            mode="also"
            canRetract={editable}
            emptyText="Nobody is linked by these bases."
            onRetract={(lead, basis) => {
              onRetract({ lead, basis });
            }}
          />
          <LoadMore pages={pages} />
          <p className="text-[12.5px] text-fg-3">
            {fixes.length} {fixes.length === 1 ? 'correction' : 'corrections'} applied
            {pages.hasMore ? ' so far' : ''}
            {fixes.length > 0 ? `: ${fixes.join('; ')}` : ''}.
          </p>
        </>
      )}
    </div>
  );
}

/** What the figures cannot see: coverage label, people without a tracked touch, no consent. */
function CoverageLine({ measurement }: { measurement: Measurement }) {
  const { coverage, views } = measurement;
  const label = coverageLabel(coverage.label);
  const noConsent = Math.max(0, coverage.events.all_conversions - coverage.events.by_consented);
  return (
    <p className="text-[12.5px] text-fg-3">
      {label !== undefined ? <span className="font-medium text-fg-2">{label}. </span> : null}
      Conversions not attributable: {formatCount(coverage.persons.converted_no_tracked_touch)}{' '}
      without a tracked touch, {formatCount(views.no_crm_person)} visitors without a CRM person.
      {noConsent > 0
        ? ` Attribution of ${formatCount(noConsent)} conversion ${noConsent === 1 ? 'event' : 'events'} without consent: ${NO_CONSENT_TEXT}.`
        : ''}{' '}
      Totals are counted from these lists. Attribution is observational.
    </p>
  );
}

/**
 * The Leads tab (mockup `cpLeads`): the Sourced, Influenced and Last non-direct switch with counts
 * from `Measurement.views`, driven by `?model=`; the lead list of the chosen model; the people
 * linked by other bases; retraction with a required reason; a manual link with required evidence;
 * and the aliases panel. A reader sees the same with the controls disabled.
 */
export function LeadsTab({
  campaign,
  editable,
  model: forced,
}: {
  campaign: Campaign;
  editable: boolean;
  /** The model when the page already parsed the URL; otherwise it is read from `?model=`. */
  model?: LeadModel;
}) {
  const search = useSearch({ strict: false });
  const patchSearch = useSearchPatch<CampaignSearch>();
  const model = forced ?? leadModelOf(campaignSearchSchema.parse(search));
  const measurement = useQuery(measurementQuery(campaign.key));
  const [target, setTarget] = useState<Target>();
  const [adding, setAdding] = useState(false);
  const [importing, setImporting] = useState(false);
  const views = measurement.data?.views;

  const lookback = measurement.data?.goal?.lookback_days;
  const options = LEAD_MODELS.map((value) => {
    const name = modelLabel(value, lookback);
    return { value, label: views ? `${name} · ${formatCount(views[value])}` : name };
  });

  return (
    <div className="flex flex-col gap-3.5">
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="text-[13px] font-semibold">Attributed leads</h3>
        <span className="flex-1" />
        <SegmentedControl<LeadModel>
          label="Attribution model"
          value={model}
          options={options}
          onValueChange={(next) => {
            patchSearch({ model: next === 'sourced' ? undefined : next });
          }}
        />
        <Button
          size="sm"
          disabled={!editable}
          title={editable ? undefined : READ_ONLY_REASON}
          onClick={() => {
            setAdding(true);
          }}
        >
          <Icon icon={Plus} size={14} />
          Link a person
        </Button>
        {showsImport(campaign) ? (
          <Button
            size="sm"
            disabled={!editable}
            title={editable ? undefined : READ_ONLY_REASON}
            onClick={() => {
              setImporting(true);
            }}
          >
            <Icon icon={Upload} size={14} />
            Import attendees
          </Button>
        ) : null}
      </div>
      <p className="text-[12.5px] text-fg-3">
        These lists hold people with a tracked touch only. Influenced includes everyone with any
        touch, so it is never smaller than Sourced or Last non-direct. Influenced is not additive
        across campaigns: a person can be influenced by several.
      </p>

      <ModelLeads
        key={model}
        campaign={campaign}
        model={model}
        editable={editable}
        onRetract={setTarget}
      />
      <AlsoLinked
        campaign={campaign}
        editable={editable}
        measurement={measurement.data}
        onRetract={setTarget}
      />
      {measurement.data ? <CoverageLine measurement={measurement.data} /> : null}
      <AliasesPanel campaign={campaign} editable={editable} />

      {target ? (
        <RetractDialog
          campaign={campaign}
          lead={target.lead}
          basis={target.basis}
          open
          onOpenChange={(open) => {
            if (!open) setTarget(undefined);
          }}
        />
      ) : null}
      {importing ? (
        <AttendeeImportDialog
          campaign={campaign}
          open
          onOpenChange={(open) => {
            if (!open) setImporting(false);
          }}
        />
      ) : null}
      {adding ? (
        <AddLeadDialog
          campaign={campaign}
          open
          onOpenChange={(open) => {
            if (!open) setAdding(false);
          }}
        />
      ) : null}
    </div>
  );
}
