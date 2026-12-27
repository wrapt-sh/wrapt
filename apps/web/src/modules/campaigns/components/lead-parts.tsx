import { formatDay } from '../model';
import type { Lead, LeadBasis, LeadBasisKind, LeadModel } from '../types';

/** The mockup's `cpBasisLabel`. */
export const BASIS_LABEL: Readonly<Record<LeadBasisKind, string>> = {
  touch: 'Tracked touch',
  self_reported: 'Self-reported',
  code: 'Code',
  event_import: 'Event import',
  manual: 'Manual',
};

/** The mockup's model buttons; the Influenced duration comes from the goal's lookback. */
export function modelLabel(model: LeadModel, lookbackDays?: number | null): string {
  if (model === 'sourced') return 'Sourced (first touch)';
  if (model === 'last_non_direct') return 'Last non-direct';
  return typeof lookbackDays === 'number'
    ? `Influenced (any touch in ${String(lookbackDays)} days)`
    : 'Influenced (any touch)';
}

export const MODEL_FLAG: Readonly<Record<LeadModel, string>> = {
  sourced: 'Sourced',
  influenced: 'Influenced',
  last_non_direct: 'Last non-direct',
};

/** A person's name; without `dc:crm.pii` the API sends none and the row says so (plan decision 5). */
export const HIDDEN_PERSON = 'Person (hidden)';
export const personName = (lead: Pick<Lead, 'person'>): string =>
  lead.person?.name ?? HIDDEN_PERSON;

/** Not retracted (the API may omit `retracted_at` as well as send `null`). */
export const isActive = (basis: LeadBasis): boolean => typeof basis.retracted_at !== 'string';

/** The bases that still count: everything not retracted. */
export const activeBases = (lead: Pick<Lead, 'bases'>): LeadBasis[] => lead.bases.filter(isActive);

/** Models in the mockup's order, "Influenced" listed for every touch. */
export const countedAs = (lead: Pick<Lead, 'models'>): string =>
  (['sourced', 'influenced', 'last_non_direct'] as const)
    .filter((m) => lead.models.includes(m))
    .map((m) => MODEL_FLAG[m])
    .join(' · ');

/** What a basis says about how we know: the evidence text, quote or link, else the basis. */
export function howWeKnow(lead: Pick<Lead, 'bases'>): string {
  const parts = activeBases(lead).map((b) => {
    const e = b.evidence;
    const said = e?.text ?? e?.quote ?? e?.url ?? null;
    if (said !== null && said !== '') return said;
    return b.basis === 'touch' ? 'Tracked link' : BASIS_LABEL[b.basis];
  });
  return parts.join('; ');
}

/** The date the person was last linked or touched, as the table's Date column. */
export const leadDate = (lead: Pick<Lead, 'last_touch_at' | 'bases'>): string => {
  const at =
    lead.last_touch_at ??
    lead.bases
      .map((b) => b.at)
      .sort()
      .at(-1) ??
    null;
  return at === null ? '–' : formatDay(at);
};

/** Why a control is disabled for a reader (the server stays the authority). */
export const READ_ONLY_REASON = 'You can view this campaign but not change it.';
