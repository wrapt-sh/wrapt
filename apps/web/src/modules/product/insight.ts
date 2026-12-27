import type { SavedInsight } from '@wrapt/api-client/platform';
import type {
  AdHocQuery,
  EventSelector,
  FunnelQuery,
  QueryFilter,
  RetentionQuery,
  TimeRange,
} from './types';

/*
 * The pure rules of the Funnels and Retention tabs (DT6a G1, G2): reading a saved insight's C3
 * query, the words the screens use for events, units and windows, and building the query the edit
 * dialogs send. The C3 step has no label, so a step is named after its event.
 */

const DAY = 24 * 60;
export const MAX_WINDOW_MINUTES = 90 * DAY;

/** `repo_connected` is "Repo connected". */
export function humanise(event: string): string {
  const text = event.replaceAll(/[_-]+/g, ' ').trim();
  return text === '' ? event : text.charAt(0).toUpperCase() + text.slice(1);
}

export const eventNames = (selector: EventSelector): string[] =>
  typeof selector === 'string' ? [selector] : Array.isArray(selector) ? selector : selector.any_of;

/** The step's text: "Repo connected", or "A or B" for several events. */
export const stepLabel = (selector: EventSelector): string =>
  eventNames(selector).map(humanise).join(' or ');

export const selectorKey = (selector: EventSelector): string => eventNames(selector).join(',');

export type Unit = 'user' | 'account' | 'visitor';

/** "Workspaces": an account is a workspace (PRD-07 PA-FR-18). */
export const unitPlural = (unit: Unit): string =>
  unit === 'account' ? 'Workspaces' : unit === 'user' ? 'Users' : 'Visitors';
export const unitSingular = (unit: Unit): string =>
  unit === 'account' ? 'workspace' : unit === 'user' ? 'user' : 'visitor';

const DURATION = /^(\d+)([mhdw])$/;
const MINUTES = { m: 1, h: 60, d: DAY, w: 7 * DAY } as const;

/** A duration such as `30d` or `90m` in minutes; `undefined` when it is not one. */
export function durationMinutes(text: string): number | undefined {
  const m = DURATION.exec(text);
  return m ? Number(m[1]) * MINUTES[m[2] as keyof typeof MINUTES] : undefined;
}

const plural = (n: number, word: string): string => `${String(n)} ${word}${n === 1 ? '' : 's'}`;

/** `30d` is "30 days", `90m` is "90 minutes"; whole hours and days read in the larger unit. */
export function durationText(text: string): string {
  const minutes = durationMinutes(text);
  if (minutes === undefined) return text;
  if (minutes % DAY === 0) return plural(minutes / DAY, 'day');
  if (minutes % 60 === 0) return plural(minutes / 60, 'hour');
  return plural(minutes, 'minute');
}

/** The days a range reaches back (`last`) or spans (`between`); `undefined` when unreadable. */
export function rangeDays(range: TimeRange): number | undefined {
  if ('last' in range) {
    const minutes = durationMinutes(range.last);
    return minutes === undefined ? undefined : Math.max(1, Math.round(minutes / DAY));
  }
  return Math.max(1, Math.round((Date.parse(range.to) - Date.parse(range.from)) / (DAY * 60000)));
}

export const isFunnel = (q: unknown): q is FunnelQuery =>
  typeof q === 'object' && q !== null && (q as { kind?: unknown }).kind === 'funnel';
export const isRetention = (q: unknown): q is RetentionQuery =>
  typeof q === 'object' && q !== null && (q as { kind?: unknown }).kind === 'retention';

export const funnelOf = (insight: SavedInsight): FunnelQuery | undefined =>
  isFunnel(insight.query) ? insight.query : undefined;
export const retentionOf = (insight: SavedInsight): RetentionQuery | undefined =>
  isRetention(insight.query) ? insight.query : undefined;

export const asQuery = (query: FunnelQuery | RetentionQuery): AdHocQuery => query;

/** The subtitle of a retention panel: the return event named (PRD-07 §6). */
export function returnNote(
  query: RetentionQuery,
  unit: Unit,
  metricName: string | undefined,
): string {
  const who = unitPlural(unit).toLowerCase();
  const when = `in ${query.period} N`;
  const ret = query.return;
  if ('metric' in ret) return `Share of ${who} active per ${metricName ?? ret.metric} ${when}`;
  if ('event' in ret) return `Share of ${who} with ${stepLabel(ret.event).toLowerCase()} ${when}`;
  return `Share of ${who} active ${when}`;
}

/** The text of a filter operand for the editor. */
export function operandText(filter: Pick<QueryFilter, 'value'>): string {
  const render = (v: unknown): string =>
    v === undefined || v === null
      ? ''
      : typeof v === 'string'
        ? v
        : typeof v === 'number' || typeof v === 'boolean'
          ? String(v)
          : Array.isArray(v)
            ? v.map(render).join(', ')
            : JSON.stringify(v);
  return render(filter.value);
}

/** The catalog's value types (`GET /analytics/catalog/dimensions`). */
export type OperandType = 'string' | 'number' | 'bool' | 'date' | 'any';

/** The catalog type of a filter field: its own entry, else `properties.*`, else open (`any`). */
export function operandType(
  field: string,
  dimensions: readonly { name: string; value_type: string }[],
): OperandType {
  const name = field.trim();
  const found =
    dimensions.find((d) => d.name === name) ??
    dimensions.find(
      (d) =>
        d.name.endsWith('.*') &&
        name.startsWith(d.name.slice(0, -1)) &&
        name.length > d.name.length - 1,
    );
  const t = found?.value_type;
  return t === 'string' || t === 'number' || t === 'bool' || t === 'date' ? t : 'any';
}

export type OperandResult = { ok: true; value: unknown } | { ok: false; message: string };

const ISO = /^\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}(?::\d{2}(?:\.\d+)?)?(?:Z|[+-]\d{2}:?\d{2})?)?$/;
const NUMBER = /^[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$/;

const asNumber = (text: string): number | undefined => {
  const t = text.trim();
  const n = NUMBER.test(t) ? Number(t) : Number.NaN;
  return Number.isFinite(n) ? n : undefined;
};

function single(type: OperandType, text: string): OperandResult {
  const t = text.trim();
  switch (type) {
    case 'number': {
      const n = asNumber(t);
      return n === undefined ? { ok: false, message: 'a number' } : { ok: true, value: n };
    }
    case 'bool':
      return t === 'true' || t === 'false'
        ? { ok: true, value: t === 'true' }
        : { ok: false, message: 'true or false' };
    case 'date':
      return ISO.test(t) && !Number.isNaN(Date.parse(t))
        ? { ok: true, value: t }
        : { ok: false, message: 'a date such as 2026-10-19' };
    case 'any': {
      // An open property holds text or numbers: a number reads as one.
      const n = asNumber(t);
      return { ok: true, value: n ?? text };
    }
    default:
      return { ok: true, value: text };
  }
}

/**
 * The operand of one filter row as the C3 query wants it: a number for a numeric field, a boolean
 * for a boolean one, text (and ISO dates) as text, and a list of typed items for `in` / `not_in`
 * (separated by commas). `message` names what the value must be when it does not fit.
 */
export function parseOperand(type: OperandType, op: string, text: string): OperandResult {
  const bad = (what: string): OperandResult => ({ ok: false, message: what });
  if (op === 'in' || op === 'not_in') {
    if (type === 'bool' || type === 'date')
      return bad('a single value: lists need text or numbers');
    const items = text
      .split(',')
      .map((i) => i.trim())
      .filter((i) => i !== '');
    if (items.length === 0 || items.length > 100)
      return bad('1 to 100 values, separated by commas');
    const parsed = items.map((i) => single(type, i));
    const fail = parsed.find((p) => !p.ok);
    if (fail?.ok === false) return bad(`${fail.message} for every item`);
    const values = parsed.map((p) => (p.ok ? p.value : undefined));
    // A list holds only text or only numbers.
    if (type === 'any' && !values.every((v) => typeof v === 'number'))
      return { ok: true, value: items };
    return { ok: true, value: values };
  }
  if (op === 'contains') return text === '' ? bad('some text') : { ok: true, value: text };
  if (op === 'gt' || op === 'gte' || op === 'lt' || op === 'lte') {
    if (type === 'string' || type === 'bool') return bad('a number or date field');
    return type === 'date' ? single('date', text) : single('number', text);
  }
  return single(type, text);
}
