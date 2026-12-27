import { fmtDate } from './format';
import type { Flag, FlagChange, FlagEnvironment, FlagRule } from './types';

/** The flags in list order: active first, then archived; newest number first in each. */
export function sortFlags<T extends Pick<Flag, 'state' | 'number'>>(flags: readonly T[]): T[] {
  const rank = (f: T): number => (f.state === 'archived' ? 1 : 0);
  return [...flags].sort((a, b) => rank(a) - rank(b) || b.number - a.number);
}

/** JSON.stringify returns undefined for undefined/functions despite its typing. */
function stringifyJson(value: unknown): string {
  const text = JSON.stringify(value) as string | undefined;
  return text ?? '';
}

/** A flag value as text: strings plain, the rest as JSON. */
export function valueText(value: unknown): string {
  if (typeof value === 'string') return value === '' ? '""' : value;
  return stringifyJson(value) || 'null';
}

/** The text a value field starts from (`json` pretty-printed is not needed: one line is enough). */
export function valueDraft(type: Flag['flag_type'], value: unknown): string {
  if (type === 'string') return typeof value === 'string' ? value : '';
  return value === undefined ? '' : stringifyJson(value);
}

/** The value a text field means, in the flag's type; an error line when it is not one. */
export function parseValue(
  type: Flag['flag_type'],
  text: string,
): { ok: true; value: unknown } | { ok: false; error: string } {
  const t = text.trim();
  switch (type) {
    case 'boolean':
      return t === 'true' || t === 'false'
        ? { ok: true, value: t === 'true' }
        : { ok: false, error: 'Choose true or false.' };
    case 'number': {
      const n = Number(t);
      return t !== '' && Number.isFinite(n)
        ? { ok: true, value: n }
        : { ok: false, error: 'Enter a number.' };
    }
    case 'string':
      return { ok: true, value: text };
    case 'json':
      try {
        return { ok: true, value: JSON.parse(t) as unknown };
      } catch {
        return { ok: false, error: 'Enter valid JSON.' };
      }
  }
}

export const percent = (share: number): string => `${String(Math.round(share * 1000) / 10)}%`;

/** One rule in words (names, never ids): `Rollout 50% to 21`, `Force true`, `Experiment AB-14`. */
export function ruleText(rule: FlagRule): string {
  const who = rule.condition === undefined || rule.condition === null ? '' : ' for matching units';
  switch (rule.kind) {
    case 'experiment':
      return `Experiment ${rule.experiment ?? ''}`.trim();
    case 'rollout':
      return `Rollout ${percent(rule.coverage ?? 1)} to ${valueText(rule.value)}${who}`;
    case 'force':
      return `Force ${valueText(rule.value)}${who}`;
  }
}

/** The environment's rules without the kill rule (the kill switch has its own line). */
export const visibleRules = (env: FlagEnvironment): FlagRule[] =>
  env.rules.filter((r) => r.id !== 'kill');

/** The running tests of the environment's experiment rules: what a kill there stops. */
export const environmentExperiments = (env: FlagEnvironment): string[] =>
  env.rules.flatMap((r) => (r.kind === 'experiment' && r.experiment ? [r.experiment] : []));

const obj = (v: unknown): Record<string, unknown> | undefined =>
  typeof v === 'object' && v !== null && !Array.isArray(v)
    ? (v as Record<string, unknown>)
    : undefined;

/** One audited change in words. The before and after are opaque JSON, so every shape has a fallback. */
export function changeSummary(change: FlagChange): string {
  const before = obj(change.before);
  const after = obj(change.after);
  if (before === undefined && after !== undefined && change.environment == null)
    return 'Flag created';
  if (after?.['killed'] === true) return 'Kill switch turned on';
  if (before?.['killed'] === true && after?.['killed'] === false) return 'Kill switch cleared';
  if (after?.['state'] === 'archived') return 'Flag archived';
  const was = before?.['rules'];
  const now = after?.['rules'];
  if (Array.isArray(was) && Array.isArray(now))
    return `Rules changed (${String(was.length)} to ${String(now.length)})`;
  if (change.environment == null) return 'Flag updated';
  return 'Changed';
}

/** `Oct 12` style date for the history. */
export const changeDate = (change: FlagChange): string => fmtDate(change.at);
