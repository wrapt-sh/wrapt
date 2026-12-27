import { formatDay, formatMoney } from './model';
import type {
  LinkKind,
  CampaignStatus,
  EditorDoc,
  Goal,
  Money,
  SetGoal,
  SpendHistoryEntry,
  TaskIndexRow,
} from './types';

/*
 * Pure helpers of the campaign page (CM2 W3): the description round trip, the goal rules, the
 * link preview text, the task glyph and the burn of one currency. No React, no requests.
 */

// ---- description -------------------------------------------------------------------------

/**
 * `EditorDoc` is opaque in the contract. The editor of this app works in Markdown (the Tasks
 * description does too), so the page stores `{ markdown }`, which is what the stateful fake
 * keeps. A document without a `markdown` string reads as empty.
 */
export function descriptionMarkdown(doc: EditorDoc | null): string {
  const value = doc?.['markdown'];
  return typeof value === 'string' ? value : '';
}

/** The patch value of a Markdown text: empty clears the description. */
export const toDescription = (markdown: string): EditorDoc | null =>
  markdown.trim() === '' ? null : { markdown };

// ---- goal --------------------------------------------------------------------------------

/** The goal edits that need a reason: any change to a goal once the campaign has left planning. */
export const goalNeedsReason = (status: CampaignStatus): boolean =>
  status !== 'draft' && status !== 'planned';

export interface GoalInput {
  metric_key: string;
  target: number;
  direction: 'up' | 'down';
  due_date: string;
  window_days: 30 | 90;
}

/** Whether the typed goal differs from the current one (a first goal always differs). */
export function goalChanged(current: Goal | null, next: GoalInput): boolean {
  if (!current) return true;
  return (
    current.metric_key !== next.metric_key ||
    current.target !== next.target ||
    current.direction !== next.direction ||
    current.due_date !== next.due_date ||
    current.window_days !== next.window_days
  );
}

/**
 * The goal to send for an edit: the typed fields on top of what the dialog does not edit. A goal
 * is replaced as a whole (a new version), so the attribution model, the secondary metrics and
 * the guardrails of the current goal are carried over; omitting them would reset them.
 */
export function goalReplacement(current: Goal | null, typed: GoalInput, reason: string): SetGoal {
  return {
    ...(current ? { model: current.model } : {}),
    ...typed,
    ...(current ? { secondary: current.secondary, guardrails: current.guardrails } : {}),
    ...(reason.trim() === '' ? {} : { reason: reason.trim() }),
  };
}

export const DIRECTION_LABEL: Readonly<Record<'up' | 'down', string>> = {
  up: 'Higher is better',
  down: 'Lower is better',
};

// ---- spend -------------------------------------------------------------------------------

/** The meter's level class of the mockup: over the plan is `full`, above 85 percent `hot`. */
export function budgetLevel(ratio: number): 'full' | 'hot' | undefined {
  return ratio > 1 ? 'full' : ratio > 0.85 ? 'hot' : undefined;
}

export const percent = (ratio: number): string => `${String(Math.round(ratio * 100))}%`;

const SPEND_FIELD: Readonly<Record<string, string>> = {
  date: 'Date',
  amount: 'Amount',
  channel: 'Channel',
  note: 'Note',
  invoice_url: 'Invoice link',
};

const isMoney = (value: unknown): value is Money =>
  typeof value === 'object' &&
  value !== null &&
  typeof (value as Money).amount_minor === 'number' &&
  typeof (value as Money).currency === 'string';

function spendValue(field: string, value: unknown): string {
  if (value === null || value === undefined || value === '') return 'empty';
  if (isMoney(value)) return formatMoney(value);
  if (field === 'date' && typeof value === 'string') return formatDay(value);
  return typeof value === 'string' ? value : JSON.stringify(value);
}

/** The lines of one history entry of a spend row: "Amount: $100 -> $120", one per field. */
export function describeSpendChange(entry: Pick<SpendHistoryEntry, 'from' | 'to'>): string[] {
  return Object.keys(entry.to).map(
    (field) =>
      `${SPEND_FIELD[field] ?? field}: ${spendValue(field, entry.from[field])} \u2192 ${spendValue(field, entry.to[field])}`,
  );
}

// ---- tasks and links ---------------------------------------------------------------------

export type TaskGlyph = 'backlog' | 'todo' | 'doing' | 'review' | 'done' | 'canceled';
const GLYPHS: readonly string[] = ['backlog', 'todo', 'doing', 'review', 'done', 'canceled'];

/** A suggested task shows the dashed backlog glyph; an unknown status reads as todo. */
export function taskGlyph(status: string): TaskGlyph {
  if (status === 'suggested') return 'backlog';
  return (GLYPHS.includes(status) ? status : 'todo') as TaskGlyph;
}

export const isSuggested = (task: Pick<TaskIndexRow, 'status'>): boolean =>
  task.status === 'suggested';

/** The short link shown next to a code (the fictional short domain of the mockup). */
export const shortLink = (code: string): string => `go.wrapt.example/${code}`;

/** Medium choices of the link builder, with the source suggestions by channel. */
export const MEDIUMS = [
  'social',
  'email',
  'cpc',
  'referral',
  'event',
  'newsletter',
  'organic',
] as const;

/** `LinkedIn` becomes `linkedin`: utm values are lower case with no spaces. */
export const utmValue = (text: string): string =>
  text
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9._-]+/g, '-')
    .replace(/^-+|-+$/g, '');

/** A destination the link builder accepts: an http or https URL. */
export function isHttpUrl(text: string): boolean {
  try {
    const url = new URL(text);
    return url.protocol === 'http:' || url.protocol === 'https:';
  } catch {
    return false;
  }
}

/** The words for the `warnings` the server raises on a created link. */
export function linkWarningText(code: string): string {
  switch (code) {
    case 'campaigns.link_hosts_unset':
      return 'No list of tracked domains is set, so this destination was not checked.';
    default:
      return (
        code
          .replace(/^campaigns\./, '')
          .replace(/_/g, ' ')
          .replace(/^./, (c) => c.toUpperCase()) + '.'
      );
  }
}

export const LINK_KIND_LABEL: Readonly<Record<LinkKind, string>> = {
  brief: 'Brief',
  creative: 'Creative',
  landing_page: 'Landing page',
  tracker: 'Tracker',
  recording: 'Recording',
};
