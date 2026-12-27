import { formatDay, formatMoney } from './model';
import {
  PARTNER_STAGES,
  PARTNER_STAGE_LABEL,
  type Money,
  type Partner,
  type PartnerDeliverable,
  type PartnerStage,
} from './types';

/*
 * Pure helpers of the Partners tab (CM4): the pipeline columns, the "what we gave / what we got"
 * lines of the mockup, the cost, the access expiry and the traffic text. No React and no requests.
 * Sign-ups per link do not exist yet (`traffic.signups` is always `null`): the text says "not
 * available yet" and never shows a zero.
 */

export interface StageGroup {
  stage: PartnerStage;
  label: string;
  items: Partner[];
}

/** The partners by stage, in pipeline order; every stage is present, empty ones with no items. */
export function groupByStage(partners: readonly Partner[]): StageGroup[] {
  return PARTNER_STAGES.map((stage) => ({
    stage,
    label: PARTNER_STAGE_LABEL[stage],
    items: partners.filter((p) => p.stage === stage),
  }));
}

const count = (n: number): string => n.toLocaleString('en-US');

/** `commitnotes.example/reviews/acme` from a full address; text that is not a URL stays as is. */
export function hostPath(url: string): string {
  try {
    const parsed = new URL(url);
    const path = parsed.pathname === '/' ? '' : parsed.pathname.replace(/\/+$/, '');
    return `${parsed.host}${path}`;
  } catch {
    return url;
  }
}

/** "60-day trial, expires Dec 4", "Free plan", or "Not yet" when no access was recorded. */
export function gaveSummary(partner: Pick<Partner, 'access'>): string {
  const access = partner.access;
  if (access === null) return 'Not yet';
  let what: string;
  if (access.kind === 'trial')
    what = access.length_days === null ? 'Trial' : `${String(access.length_days)}-day trial`;
  else if (access.kind === 'free_plan') what = 'Free plan';
  else what = 'Access';
  return access.expires_at === null ? what : `${what}, expires ${formatDay(access.expires_at)}`;
}

const KIND_TEXT: Readonly<Record<PartnerDeliverable['kind'], string>> = {
  review: 'Review',
  post: 'Post',
  video: 'Video',
  other: 'Deliverable',
};

function gotLine(d: PartnerDeliverable): string | undefined {
  if (d.status === 'dropped') return undefined;
  const what = d.kind === 'other' ? d.title : KIND_TEXT[d.kind];
  if (d.status === 'published') {
    const where = d.url === null ? '' : ` at ${hostPath(d.url)}`;
    const when = d.published_on === null ? '' : `, published ${formatDay(d.published_on)}`;
    return `${what}${where}${when}`;
  }
  return d.due === null ? `${what} promised` : `${what} promised by ${formatDay(d.due)}`;
}

/** What the partner delivered or promised, one line per deliverable, or "None yet". */
export function gotSummary(partner: Pick<Partner, 'deliverables'>): string {
  const lines = partner.deliverables.flatMap((d) => gotLine(d) ?? []);
  return lines.length === 0 ? 'None yet' : lines.join('; ');
}

/** The fee plus the value given, per currency ("$600 + €80"); nothing is converted. */
export const costText = (cost: readonly Money[]): string =>
  cost.length === 0 ? '–' : cost.map(formatMoney).join(' + ');

export type ExpiryState = 'none' | 'ok' | 'soon' | 'expired';

/** Days from `today` to `date`, both `YYYY-MM-DD`; negative when `date` is past. */
export function daysUntil(date: string, today: string): number {
  const ms = Date.parse(`${date}T00:00:00Z`) - Date.parse(`${today}T00:00:00Z`);
  return Math.round(ms / 86_400_000);
}

/** The access expiry: none, ok, soon (within 14 days, today included) or expired. */
export function expiryState(partner: Pick<Partner, 'access'>, today: string): ExpiryState {
  const expires = partner.access?.expires_at ?? null;
  if (expires === null) return 'none';
  const days = daysUntil(expires, today);
  if (days < 0) return 'expired';
  return days <= 14 ? 'soon' : 'ok';
}

export const NO_SIGNUPS_TEXT = 'not available yet';

/**
 * "1,180 visits · Sign-ups: not available yet", or "No traffic yet" when there is no link
 * traffic. Sign-ups show a number only once the server sends one, never a zero for `null`.
 */
export function trafficText(partner: Pick<Partner, 'traffic'>): string {
  const traffic = partner.traffic;
  if (traffic === null) return 'No traffic yet';
  const visits =
    traffic.visits === null ? 'Visits: not known yet' : `${count(traffic.visits)} visits`;
  const signups =
    traffic.signups === null
      ? `Sign-ups: ${NO_SIGNUPS_TEXT}`
      : `${count(traffic.signups)} sign-ups`;
  return `${visits} · ${signups}`;
}

/** "12,400 readers" or "Reach unknown". */
export function reachText(partner: Pick<Partner, 'reach'>): string {
  return partner.reach === null ? 'Reach unknown' : `${count(partner.reach.audience)} readers`;
}

/** Access can be recorded at any stage except a declined partner. */
export const canRecordAccess = (stage: PartnerStage): boolean => stage !== 'declined';

/** What the compose dialog opens with for a partner (mockup `mlComposePartner`). */
export interface PartnerCompose {
  to: { name: string; email: string }[];
  srcLabel: string;
  ctx: string;
  subject: string;
}

/**
 * The prefill of Send email on a partner. The partner record holds no address, so To starts empty
 * and the sender types it (it is never guessed from the outlet's domain). The context tag is the
 * outlet; the subject "Following up on your <outlet> review" is filled only when a review
 * deliverable exists, else it is left for the sender.
 */
export function partnerCompose(
  campaign: { name: string },
  partner: Pick<Partner, 'person' | 'outlet' | 'deliverables'>,
): PartnerCompose {
  const review = partner.deliverables.some((d) => d.kind === 'review');
  return {
    to: [],
    srcLabel: `From ${campaign.name}, partner ${partner.person.name}`,
    ctx: partner.outlet,
    subject: review && partner.outlet !== '' ? `Following up on your ${partner.outlet} review` : '',
  };
}

/**
 * Where the Google sign-in returns to from a partner's dialog: the campaign's path on the Partners
 * tab with the partner selected, so the selection and the kept draft come back together.
 */
export function partnerReturnTo(pathname: string, partnerId: string): string {
  return `${pathname}?tab=partners&partner=${encodeURIComponent(partnerId)}`;
}
