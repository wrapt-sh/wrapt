import type { TimelineItem } from '../types';

/*
 * What a timeline row says (CC4b S4, ADR-0081): the item's kind in words, from the payload the
 * backend writes (`service/timeline.rs`, `service/meetings.rs`, `service/mirror.rs`). The words are
 * kept apart from the markup so the rules can be tested; names of stages and people are filled in
 * by the row, which holds the pipeline and the people directory.
 */

export type TimelineGlyph = 'crm' | 'meeting' | 'task' | 'note' | 'enrichment' | 'email';

export interface Described {
  glyph: TimelineGlyph;
  /** The row's sentence. `{from}`, `{to}` and `{stage}` stand for stage names. */
  label: string;
  /** A short line under it: the reason, the summary. */
  detail?: string;
  /** A private meeting: no title, no summary, only the day and the link (OR-25). */
  private?: boolean;
  /** A person key (`P-n`) or a user id the row names, in `who`. */
  who?: { from?: string | undefined; to?: string | undefined; person?: string | undefined };
  stages?: { from?: string | undefined; to?: string | undefined; stage?: string | undefined };
}

const asRecord = (value: unknown): Record<string, unknown> =>
  typeof value === 'object' && value !== null ? (value as Record<string, unknown>) : {};
const asString = (value: unknown): string | undefined =>
  typeof value === 'string' && value !== '' ? value : undefined;

const MEETING_STATE: Record<string, string> = {
  scheduled: 'Meeting scheduled',
  held: 'Meeting held',
  cancelled: 'Meeting cancelled',
  canceled: 'Meeting cancelled',
  summarized: 'Meeting summarized',
};

export function describeItem(item: Pick<TimelineItem, 'kind' | 'payload'>): Described {
  const payload = asRecord(item.payload);
  const [group = '', rest = ''] = item.kind.split('.', 2);
  switch (item.kind) {
    case 'crm.created':
      return {
        glyph: 'crm',
        label: payload['entity'] === 'deal' ? 'Deal created' : 'Company created',
        ...(asString(payload['stage']) ? { stages: { stage: asString(payload['stage']) } } : {}),
      };
    case 'crm.stage_changed':
      return {
        glyph: 'crm',
        label: 'Moved from {from} to {to}',
        stages: { from: asString(payload['from_stage']), to: asString(payload['to_stage']) },
      };
    case 'crm.owner_changed':
      return {
        glyph: 'crm',
        label: 'Owner changed',
        who: { from: asString(payload['from']), to: asString(payload['to']) },
      };
    case 'crm.closed': {
      const outcome = payload['outcome'] === 'won' ? 'Won' : 'Lost';
      const reason = asString(payload['reason']);
      return { glyph: 'crm', label: `Closed as ${outcome}`, ...(reason ? { detail: reason } : {}) };
    }
    case 'crm.reopened':
      return {
        glyph: 'crm',
        label: 'Reopened in {stage}',
        stages: { stage: asString(payload['stage']) },
      };
    case 'crm.contact_added':
      return { glyph: 'crm', label: 'Contact added', who: { person: asString(payload['person']) } };
    case 'crm.deleted':
      return { glyph: 'crm', label: 'Company archived' };
    case 'crm.restored':
      return { glyph: 'crm', label: 'Company restored' };
    case 'enrichment.applied': {
      const fields = Array.isArray(payload['fields']) ? payload['fields'].length : 0;
      return {
        glyph: 'enrichment',
        label: 'Profile filled in by a loop',
        ...(fields > 0 ? { detail: `${String(fields)} ${fields === 1 ? 'field' : 'fields'}` } : {}),
      };
    }
    case 'task.created':
      return { glyph: 'task', label: 'Task created', ...title(payload) };
    case 'task.completed':
      return { glyph: 'task', label: 'Task completed', ...title(payload) };
    case 'note.attached':
      return { glyph: 'note', label: 'Note attached' };
    case 'email.sent':
      return { glyph: 'email', label: asString(payload['subject']) ?? 'Email sent' };
  }
  if (group === 'meeting') {
    if (payload['private'] === true)
      return { glyph: 'meeting', label: 'Private meeting', private: true };
    const summary = asString(payload['summary']);
    return {
      glyph: 'meeting',
      label: MEETING_STATE[rest] ?? 'Meeting',
      ...(summary ? { detail: summary } : {}),
    };
  }
  const glyph: TimelineGlyph =
    group === 'task' || group === 'note' || group === 'crm' ? group : 'crm';
  return { glyph, label: item.kind.replace(/[._]/g, ' ').replace(/^./, (c) => c.toUpperCase()) };
}

/** The title the row falls back to when the item names no entity to show as a chip. */
const title = (payload: Record<string, unknown>): { detail?: string } => {
  const value = asString(payload['title']);
  return value ? { detail: value } : {};
};

/** Where an email started (ADR-0110 section 11 B2): the words before the chip, and the chip's key. */
export interface EmailSource {
  text: string;
  /** A key (`M-43`, `L-9`, `PC-7`, `L-9/run-14`) shown as an entity chip after `text`. */
  ref?: string | undefined;
  /** The source's name when it has no key to chip (a partner); never a raw id. */
  label?: string | undefined;
  /** Where the label leads: the campaign's partner tab for a partner source. */
  href?: string | undefined;
}

export interface DescribedEmail {
  /** The sender's name from the payload: the sender is not always the viewer. */
  sender: string;
  /** A redacted item (the viewer may not read it) keeps the sender and nothing else. */
  redacted: boolean;
  subject?: string | undefined;
  /** "to Jonas Weber, cc Lea Moreau"; absent when redacted or when nobody is named. */
  recipients?: string | undefined;
  source?: EmailSource | undefined;
}

const KEY = /^[A-Z]+-\d+(?:\/run-\d+)?$/;

const names = (value: unknown): string[] =>
  Array.isArray(value) ? value.filter((v): v is string => typeof v === 'string' && v !== '') : [];

const SOURCE_TEXT: Record<string, string> = {
  loop_run: 'Drafted by Loop run',
  meeting: 'From meeting',
  proposal: 'From proposal',
  crm_person: 'From person',
  crm_company: 'From company',
};

/**
 * The words and the destination of an email's source, driven by `source.kind`: a key (including a
 * loop run, `L-9/run-14`) is a chip; a campaign partner (an id, never shown) leads to its campaign's
 * partner tab when the source names the campaign, else shows its label.
 */
function emailSource(value: unknown): EmailSource {
  const source = asRecord(value);
  const ref = asString(source['ref']);
  const label = asString(source['label']);
  const key = ref !== undefined && KEY.test(ref) ? ref : undefined;
  const kind = source['kind'];
  if (kind === 'campaign_partner' || kind === 'partner') {
    const campaign = asString(source['campaign_ref']) ?? asString(source['campaign']);
    const href =
      ref !== undefined && campaign !== undefined && KEY.test(campaign)
        ? `/campaigns/${campaign}?tab=partners&partner=${encodeURIComponent(ref)}`
        : undefined;
    return { text: 'From partner', label: label ?? 'partner', ...(href ? { href } : {}) };
  }
  const text = typeof kind === 'string' ? SOURCE_TEXT[kind] : undefined;
  if (text === undefined) return { text: 'By hand' };
  return key !== undefined ? { text, ref: key } : { text, ...(label ? { label } : {}) };
}

/** What an `email.sent` row says (PRD-13, ADR-0110 section 11): the payload has no body. */
export function describeEmail(item: Pick<TimelineItem, 'payload'>): DescribedEmail {
  const payload = asRecord(item.payload);
  const sender = asString(asRecord(payload['sender'])['name']) ?? 'Someone';
  if (payload['redacted'] === true) return { sender, redacted: true };
  const to = names(payload['to_names']);
  const cc = names(payload['cc_names']);
  const recipients =
    to.length === 0 && cc.length === 0
      ? undefined
      : [to.length > 0 ? `to ${to.join(', ')}` : '', cc.length > 0 ? `cc ${cc.join(', ')}` : '']
          .filter(Boolean)
          .join(', ');
  return {
    sender,
    redacted: false,
    subject: asString(payload['subject']),
    recipients,
    source: emailSource(payload['source']),
  };
}

/** The line under the subject, or the whole line of a redacted item. */
export function emailLine(email: DescribedEmail, when: string): string {
  if (email.redacted) return `Email sent by ${email.sender}, ${when}`;
  return `${email.sender}${email.recipients ? ` ${email.recipients}` : ''} · ${when}`;
}
