import type { RichTextEditorProps } from '@wrapt/editor';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, type RenderResult } from '@testing-library/react';
import type { ReactElement, ReactNode } from 'react';
import { vi, type Mock } from 'vitest';
import type {
  AdConnector,
  Campaign,
  CampaignImport,
  Funnel,
  Goal,
  Measurement,
  Money,
  Partner,
  PartnerEvent,
  PartnerFeedback,
  ReadoutWindow,
  SpendEntry,
  SpendSummary,
  TaskIndexRow,
  TrackedLink,
} from '../types';
import { makeCampaign, respondWith, sdkMock, TEMPLATES, type Reply, type Seen } from './test-kit';

/*
 * Shared setup of the campaign page tests (CM2 W3): a stateful world the fake server answers
 * from, the shell pieces the page uses (activity stream, chips, peek, editor services) swapped
 * for plain ones, a markdown editor that is a textarea, and real query invalidation, so a test
 * can see a panel refresh after a write (plan R2). Not a test file.
 */

export const peekOpen: Mock<(arg?: unknown) => void> = vi.fn();
/** The props the compose dialog was last rendered with (the real one needs the shell services). */
export const composeProps: Mock<(arg?: unknown) => void> = vi.fn();
/** A draft kept across the Google redirect: `hasDraft` answers it. */
export const mailDraft = { waiting: false };
/** The client of the rendered page; the mocked `invalidateQueries` invalidates on it. */
export const live: { client: QueryClient | undefined } = { client: undefined };

export function pageSdkMock(original: Record<string, unknown>): Record<string, unknown> {
  return {
    ...sdkMock(original),
    invalidateQueries: (filters: Parameters<QueryClient['invalidateQueries']>[0]) =>
      live.client?.invalidateQueries(filters) ?? Promise.resolve(),
    ActivityStream: ({ subject }: { subject: string }) => (
      <div data-testid="activity-stream" data-subject={subject} />
    ),
    EntityChip: ({ refId, title }: { refId: string; title?: string }) => (
      <span data-chip={refId}>{title ? `${refId} ${title}` : refId}</span>
    ),
    ComposeEmailDialog: (props: { open: boolean }) => {
      composeProps(props);
      return props.open ? <div role="dialog" aria-label="New email" /> : null;
    },
    hasDraft: () => mailDraft.waiting,
    usePeek: () => ({ ref: undefined, open: peekOpen, close: vi.fn() }),
    useEditorServices: () => ({}),
  };
}

/** `vi.mock('@wrapt/editor', ...)` body: the editor is a textarea over the Markdown. */
export function editorMock(): Record<string, unknown> {
  return {
    RichTextEditor: (props: RichTextEditorProps) => (
      <textarea
        aria-label={props.ariaLabel}
        readOnly={props.readOnly}
        defaultValue={props.value}
        onChange={(event) => props.onChange?.(event.target.value)}
      />
    ),
  };
}

export function renderPage(
  ui: (client: QueryClient) => ReactElement,
): RenderResult & { client: QueryClient } {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
  live.client = client;
  const view = render(ui(client), {
    wrapper: ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    ),
  });
  return { ...view, client };
}

// ---- the world ---------------------------------------------------------------------------

export const SOFIA = { id: 'u-sofia', name: 'Sofia Reyes', handle: '@sreyes' };
export const MARCUS = { id: 'u-marcus', name: 'Marcus Chen', handle: '@mchen' };

export interface World {
  campaign: Campaign;
  tasks: TaskIndexRow[];
  links: TrackedLink[];
  spend: SpendEntry[];
  /** Newest first, as the server answers. */
  goals: Goal[];
  partners: Partner[];
  /** Per partner id, newest first. */
  partnerEvents: Record<string, PartnerEvent[]>;
  partnerFeedback: Record<string, PartnerFeedback[]>;
  /** The measurement reads (CM3b); the defaults are an empty measurement and funnel. */
  measurement: Measurement;
  funnel: Funnel;
  readouts: ReadoutWindow[];
  /** The company currency the fake server answers with (CM7a); defaults to USD. */
  currency: string;
  /** The currency read fails (500) until a test clears this. */
  currencyFails: boolean;
  /** The ad import summary of the campaign (CM6d); empty unless a test sets it. */
  adImport?: CampaignImport;
  /** The ad connectors (CM6d), which name the platforms; none unless a test sets them. */
  adConnectors?: AdConnector[];
}

/** A measurement with no goal figures: what a campaign without a measured goal answers. */
export function makeMeasurement(over: Partial<Measurement> = {}): Measurement {
  return {
    as_of: '2026-10-20T12:00:00Z',
    corrections: 0,
    coverage: {
      events: { all_conversions: 0, by_consented: 0 },
      label: null,
      persons: { attributed_elsewhere: 0, attributed_here: 0, converted_no_tracked_touch: 0 },
      reconcilable: true,
    },
    data_through: null,
    goal: null,
    guardrails: [],
    impact: null,
    pacing: null,
    secondary: [],
    views: {
      also_linked: 0,
      influenced: 0,
      last_non_direct: 0,
      no_crm_person: 0,
      note: '',
      sourced: 0,
    },
    ...over,
  };
}

/** A funnel with no stages and no spend. */
export function makeFunnel(over: Partial<Funnel> = {}): Funnel {
  return {
    data_through: null,
    per_link: [],
    pipeline_per_spend: { currency: null, ratio: null, reason: 'no_spend' },
    stages: [],
    ...over,
  };
}

export function makeGoal(over: Partial<Goal> = {}): Goal {
  return {
    version: 1,
    metric_key: 'MET-3',
    metric_name: 'Signups',
    metric_version: 1,
    model: 'first',
    lookback_days: 30,
    curve: null,
    target: 60,
    direction: 'up',
    due_date: '2026-12-18',
    window_days: 90,
    secondary: [],
    guardrails: [],
    set_by: SOFIA,
    reason: null,
    set_at: '2026-10-01T09:00:00Z',
    ...over,
  };
}

export function makeSpend(id: string, amount: Money, over: Partial<SpendEntry> = {}): SpendEntry {
  return {
    id,
    date: '2026-10-12',
    amount,
    channel: 'LinkedIn',
    note: '',
    invoice_url: null,
    source: 'manual',
    created_by: SOFIA,
    history: [],
    created_at: '2026-10-12T09:00:00Z',
    version: 1,
    ...over,
  };
}

export const makeTask = (
  key: string,
  title: string,
  over: Partial<TaskIndexRow> = {},
): TaskIndexRow => ({
  task_key: key,
  title,
  status: 'todo',
  owner: null,
  due_date: null,
  updated_at: '2026-10-12T09:00:00Z',
  ...over,
});

export function makeLink(code: string, over: Partial<TrackedLink> = {}): TrackedLink {
  return {
    code,
    destination_url: 'https://acme.example/pricing',
    utm_source: 'linkedin',
    utm_medium: 'social',
    utm_campaign: 'mc-1',
    utm_content: code,
    utm_term: null,
    channel: '',
    placement: 'ad-d',
    partner_ref: null,
    archived: false,
    url: `https://acme.example/pricing?utm_source=linkedin&utm_medium=social&utm_campaign=mc-1&utm_content=${code}`,
    created_at: '2026-10-12T09:00:00Z',
    ...over,
  };
}

export function makeWorld(over: Partial<World> & { campaign?: Campaign } = {}): World {
  return {
    campaign: makeCampaign('MC-1', { name: 'Dev-tool bloggers', allowed_actions: [] }),
    tasks: [],
    links: [],
    spend: [],
    goals: [],
    partners: [],
    partnerEvents: {},
    partnerFeedback: {},
    measurement: makeMeasurement(),
    funnel: makeFunnel(),
    readouts: [],
    currency: 'USD',
    currencyFails: false,
    ...over,
  };
}

export function makePartner(id: string, name: string, over: Partial<Partner> = {}): Partner {
  return {
    id,
    version: 1,
    campaign_key: 'MC-1',
    person: { key: 'P-1', name },
    company: null,
    outlet: 'Commit Notes',
    outlet_url: 'https://commitnotes.example',
    stage: 'researching',
    stage_since: '2026-10-10',
    access: null,
    access_proposal: null,
    deliverables: [],
    reach: null,
    fee: null,
    value_given: null,
    cost: [],
    link: null,
    traffic: null,
    leads: 0,
    notes: '',
    feedback_count: 0,
    created_at: '2026-10-10T09:00:00Z',
    updated_at: '2026-10-10T09:00:00Z',
    ...over,
  };
}

export function makeFeedback(
  id: string,
  quote: string,
  over: Partial<PartnerFeedback> = {},
): PartnerFeedback {
  return {
    id,
    partner_id: 'p-1',
    quote,
    source: '',
    created_at: '2026-10-20T09:00:00Z',
    created_by: SOFIA,
    task_key: null,
    product_feedback: false,
    product_note_key: null,
    ...over,
  };
}

/**
 * The spend read the server builds from the entries (CM7a): one total in the company currency and
 * one burn row, both `null` without spend.
 */
export function spendSummary(world: World): SpendSummary {
  const planned = world.campaign.budget_planned;
  const currency = world.spend[0]?.amount.currency;
  const total: Money | null =
    currency === undefined
      ? null
      : { amount_minor: world.spend.reduce((n, e) => n + e.amount.amount_minor, 0), currency };
  return {
    items: world.spend,
    total,
    budget_planned: planned,
    burn:
      total === null
        ? null
        : {
            currency: total.currency,
            spent_minor: total.amount_minor,
            planned_minor: planned?.currency === total.currency ? planned.amount_minor : null,
          },
    other_currency_rows: 0,
  };
}

/**
 * Answers the page's reads from `world`. `write` sees every request first and may answer it
 * (and change the world); anything it leaves out gets the default: reads from the world, the
 * stateless UTM builder, and `{}` for writes.
 */
export function serveWorld(
  world: World,
  write?: (request: Seen, world: World) => Reply | undefined,
): void {
  const base = `/api/v1/campaigns/${world.campaign.key}`;
  respondWith((request) => {
    const custom = write?.(request, world);
    if (custom) return custom;
    if (request.method === 'GET') {
      if (request.path === base) return { body: world.campaign };
      if (request.path === `${base}/goals`) return { body: world.goals };
      if (request.path === `${base}/links`) return { body: world.links };
      if (request.path === `${base}/spend`) return { body: spendSummary(world) };
      if (request.path === `${base}/tasks`) return { body: world.tasks };
      if (request.path === `${base}/measurement`) return { body: world.measurement };
      if (request.path === `${base}/funnel`) return { body: world.funnel };
      if (request.path === `${base}/readouts`) return { body: world.readouts };
      if (request.path === `${base}/import`)
        return { body: world.adImport ?? { sources: [], reach: [], overlaps: [] } };
      if (request.path === '/api/v1/campaigns/import/connectors')
        return { body: { items: world.adConnectors ?? [] } };
      if (request.path === `${base}/leads`) return { body: { items: [], next_cursor: null } };
      if (request.path === `${base}/aliases`) return { body: [] };
      if (request.path === '/api/v1/campaigns/unmapped-answers') return { body: [] };
      if (request.path === `${base}/partners`)
        return { body: { items: world.partners, next_cursor: null } };
      const detail = new RegExp(`^${base}/partners/([^/:]+)$`).exec(request.path);
      const partner = world.partners.find((p) => p.id === detail?.[1]);
      if (partner)
        return {
          body: {
            partner,
            events: world.partnerEvents[partner.id] ?? [],
            feedback: world.partnerFeedback[partner.id] ?? [],
            lead_persons: [],
          },
        };
      if (request.path === '/api/v1/campaigns/templates') return { body: TEMPLATES };
      if (request.path === '/api/v1/campaigns/currency')
        return world.currencyFails
          ? problem(500, 'internal')
          : { body: { currency: world.currency, other_currency_rows: null } };
    }
    if (request.method === 'POST' && request.path === '/api/v1/campaigns:utm') {
      const b = request.body as {
        destination_url: string;
        source: string;
        medium: string;
        slug?: string;
      };
      return {
        body: {
          url: `${b.destination_url}?utm_source=${b.source}&utm_medium=${b.medium}&utm_campaign=${b.slug ?? ''}`,
          params: {},
          warnings: [],
        },
      };
    }
    return { body: {} };
  });
}

/** A campaigns problem has a generic `code` and the module's own in `module_code` (CM1 A10). */
const GENERIC_CODE: Readonly<Record<number, string>> = {
  403: 'forbidden',
  404: 'not_found',
  409: 'conflict',
  422: 'validation_failed',
};

export const problem = (
  status: number,
  code: string,
  extra: Record<string, unknown> = {},
): Reply => ({
  status,
  body: {
    code: code.includes('.') ? (GENERIC_CODE[status] ?? 'conflict') : code,
    ...(code.includes('.') ? { module_code: code } : {}),
    title: code,
    status,
    ...extra,
  },
});
