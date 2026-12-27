import type { Seen } from './test-kit';
import type { Lead, LeadBasis, Measurement } from '../types';

/*
 * Fictional leads and a measurement for the Leads tab tests (not a test file). Names and
 * companies are made up; domains, where any, are `.example`.
 */

export const BASE = '/api/v1/campaigns/MC-1';

export const basis = (kind: LeadBasis['basis'], over: Partial<LeadBasis> = {}): LeadBasis => ({
  basis: kind,
  at: '2026-10-12T10:00:00Z',
  created_by: null,
  evidence: null,
  link_id: null,
  retract_reason: null,
  retracted_at: null,
  ...over,
});

export const lead = (key: string, name: string | null, over: Partial<Lead> = {}): Lead => ({
  person_key: key,
  person: name === null ? null : { name },
  company: null,
  bases: [basis('touch')],
  models: ['sourced', 'influenced'],
  first_touch_at: '2026-10-10T10:00:00Z',
  last_touch_at: '2026-10-12T10:00:00Z',
  touch_count: 2,
  retracted: false,
  ...over,
});

export const measurement = (over: Partial<Measurement> = {}): Measurement => ({
  as_of: '2026-10-20T10:00:00Z',
  corrections: 0,
  coverage: {
    events: { all_conversions: 61, by_consented: 61 },
    persons: { attributed_elsewhere: 0, attributed_here: 25, converted_no_tracked_touch: 14 },
    label: null,
    reconcilable: true,
  },
  data_through: null,
  goal: null,
  guardrails: [],
  impact: null,
  pacing: null,
  secondary: [],
  views: {
    also_linked: 1,
    influenced: 8,
    last_non_direct: 3,
    no_crm_person: 2,
    note: 'influenced counts are not additive across campaigns',
    sourced: 5,
  },
  ...over,
});

export interface LeadWorld {
  measurement: Measurement;
  /** The model list by model name; pages of it by cursor. */
  byModel: Record<string, Lead[][]>;
  /** The include_retracted list, pages by cursor. */
  all: Lead[][];
  aliases: unknown[];
  unmapped: unknown[];
}

const pageAt = (pages: Lead[][], cursor: string | null) => {
  const index = cursor === null ? 0 : Number(cursor.replace('c', ''));
  return {
    items: pages[index] ?? [],
    next_cursor: index + 1 < pages.length ? `c${String(index + 1)}` : null,
  };
};

/** Answers the reads of the tab from a world; undefined for what it does not serve. */
export function serveLeads(world: LeadWorld, request: Seen): { body: unknown } | undefined {
  if (request.method !== 'GET') return undefined;
  if (request.path === `${BASE}/measurement`) return { body: world.measurement };
  if (request.path === `${BASE}/aliases`) return { body: world.aliases };
  if (request.path === '/api/v1/campaigns/unmapped-answers') return { body: world.unmapped };
  if (request.path === `${BASE}/leads`) {
    const cursor = request.params.get('cursor');
    if (request.params.get('include_retracted') === 'true')
      return { body: pageAt(world.all, cursor) };
    return {
      body: pageAt(world.byModel[request.params.get('model') ?? 'sourced'] ?? [[]], cursor),
    };
  }
  return undefined;
}

export const emptyWorld = (): LeadWorld => ({
  measurement: measurement(),
  byModel: {},
  all: [[]],
  aliases: [],
  unmapped: [],
});
