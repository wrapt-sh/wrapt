import { CAMPAIGN_METRICS, FIXTURE_TEMPLATES } from './campaigns-fixtures';
import { MEASURE_PEOPLE } from './campaigns-measure-fixtures';

/*
 * The state and fixtures of CM7a's Campaigns V1 mock (CM7b T1): the company currency (the setting
 * `campaigns.currency`, default USD), the editable templates, the holdout and A/B links, the A/B
 * tests a campaign can link, and the people an attendee import can match by email. Fictional
 * data only, `.example` domains. Kept apart from `campaigns.ts` so that file can read the
 * currency without a cycle.
 */

export const DEFAULT_COMPANY_CURRENCY = 'USD';

export interface HoldoutRec {
  audience: string;
  size_pct: number;
  duration_days: number;
  note: string | null;
}
export interface ExperimentRec {
  ab_key: string | null;
  holdout: HoldoutRec | null;
}
export interface TemplateRec {
  id: string;
  type: string;
  label: string;
  channels: string[];
  /** A funnel stage the template emphasises, or none. */
  funnel_emphasis: string | null;
  /** The suggested goal metric `MET-n`, or none. */
  goal_metric: string | null;
  milestone_tasks: string[];
  sections: string[];
  built_in: boolean;
  version: number;
  updated_at: string;
}

const TEMPLATE_TIME = '2026-10-01T09:00:00Z';
const TEMPLATE_SECTIONS = ['Overview', 'Goal', 'Tasks and links', 'Spend'];

function builtInTemplates(): TemplateRec[] {
  return FIXTURE_TEMPLATES.map((t) => ({
    id: `tpl-${t.type}`,
    type: t.type,
    label: t.label,
    channels: [...t.channels],
    funnel_emphasis: null,
    goal_metric: t.goal_metric,
    milestone_tasks: [...t.milestone_tasks],
    sections: [...TEMPLATE_SECTIONS],
    built_in: true,
    version: 1,
    updated_at: TEMPLATE_TIME,
  }));
}

/** MC-6 starts linked to AB-13, which has a lift; everything else has no link. */
function initialExperiments(): Map<string, ExperimentRec> {
  return new Map([['MC-6', { ab_key: 'AB-13', holdout: null }]]);
}

export const campaignsV1: {
  /** The company currency; the web sends it and shows it as a fixed unit. */
  currency: string;
  templates: TemplateRec[];
  nextTemplate: number;
  experiments: Map<string, ExperimentRec>;
} = {
  currency: DEFAULT_COMPANY_CURRENCY,
  templates: builtInTemplates(),
  nextTemplate: 1,
  experiments: initialExperiments(),
};

/** Back to the fixtures (called by `resetMockCampaigns`). */
export function resetCampaignsV1(): void {
  campaignsV1.currency = DEFAULT_COMPANY_CURRENCY;
  campaignsV1.templates = builtInTemplates();
  campaignsV1.nextTemplate = 1;
  campaignsV1.experiments = initialExperiments();
}

export const companyCurrency = (): string => campaignsV1.currency;

/**
 * The company currency change, for the tests and `dev:mock`; `POST /campaigns/currency:change`
 * calls it after its own check (it refuses while rows differ), but this one does not check, so a
 * test can leave rows in another currency behind.
 */
export function setMockCompanyCurrency(currency: string): void {
  campaignsV1.currency = currency;
}

export const findTemplate = (id: string): TemplateRec | undefined =>
  campaignsV1.templates.find((t) => t.id === id);

export const templateMetricLabel = (metric: string): string => CAMPAIGN_METRICS[metric] ?? metric;
export const isKnownMetric = (metric: string): boolean => metric in CAMPAIGN_METRICS;

// ---- A/B tests a campaign can link ---------------------------------------------------------

export interface AbTestFixture {
  title: string;
  status: string;
  /** The causal lift of a decided or running test with results (`interim` for a running one). */
  lift: {
    metric: string;
    variant: string;
    relative_lift: number;
    ci_low: number;
    ci_high: number;
    interim: boolean;
  } | null;
  /** Why there is no lift (`no_results` when omitted). */
  unavailable?: 'no_results' | 'srm' | 'multiple_treatments' | 'no_primary_metric';
}

export const AB_TESTS: Readonly<Record<string, AbTestFixture>> = {
  'AB-13': {
    title: 'Homepage: report demo above the fold',
    status: 'decided',
    lift: {
      metric: 'Signup rate',
      variant: 'B',
      relative_lift: 0.124,
      ci_low: 0.031,
      ci_high: 0.217,
      interim: false,
    },
  },
  'AB-14': { title: 'Pricing page: annual toggle default', status: 'running', lift: null },
  'AB-15': {
    title: 'Onboarding checklist length',
    status: 'draft',
    lift: null,
    unavailable: 'no_primary_metric',
  },
  'AB-16': {
    title: 'Docs search: suggestions on focus',
    status: 'running',
    lift: {
      metric: 'Search success',
      variant: 'B',
      relative_lift: 0.048,
      ci_low: -0.012,
      ci_high: 0.108,
      interim: true,
    },
  },
  'AB-17': {
    title: 'Trial banner: copy test',
    status: 'running',
    lift: null,
    unavailable: 'srm',
  },
  'AB-18': {
    title: 'Pricing page: three layouts',
    status: 'running',
    lift: null,
    unavailable: 'multiple_treatments',
  },
};

// ---- attendee import: who the CRM knows by email ---------------------------------------------

/**
 * The CRM persons an attendee email matches, by exact email (case-insensitive): the mock people
 * `P-801` and on, at `first.last@attendees.example`. Erased people never match.
 */
export const ATTENDEE_DIRECTORY: ReadonlyMap<string, { person_key: string; name: string }> =
  new Map(
    Object.entries(MEASURE_PEOPLE)
      .filter(([, person]) => person.erased !== true)
      .map(([person_key, person]): [string, { person_key: string; name: string }] => [
        `${person.name.toLowerCase().replaceAll(' ', '.')}@attendees.example`,
        { person_key, name: person.name },
      ]),
  );
