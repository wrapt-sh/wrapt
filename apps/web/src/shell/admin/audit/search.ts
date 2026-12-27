import type { AdminSearch } from '@/shell/routes/search-params';
import type { AuditFilters } from './api';

export const rangeLabels = {
  '1h': 'Last hour',
  '24h': '24 hours',
  '7d': '7 days',
  '30d': '30 days',
} as const;
const durations = { '1h': 3_600_000, '24h': 86_400_000, '7d': 604_800_000, '30d': 2_592_000_000 };

/** Drawer and System parameters must never start a new audit traversal. */
export function auditFilterSearch(search: AdminSearch) {
  const { category, actor, actor_type, agent, subject, action, outcome, range, from, to } = search;
  return { category, actor, actor_type, agent, subject, action, outcome, range, from, to };
}

/** Resolve relative bounds only at the start of a traversal (D12). */
export function resolveAuditFilters(search: AdminSearch, now: number): AuditFilters {
  return {
    ...(search.category?.length ? { category: search.category } : {}),
    ...(search.actor ? { actor_user_id: search.actor } : {}),
    ...(search.actor_type ? { actor_type: search.actor_type } : {}),
    ...(search.agent ? { agent_ref: search.agent } : {}),
    ...(search.subject ? { subject_ref: search.subject } : {}),
    ...(search.action ? { action: search.action } : {}),
    ...(search.outcome ? { outcome: search.outcome } : {}),
    ...(search.range && search.range !== 'custom'
      ? {
          from: new Date(now - durations[search.range]).toISOString(),
          to: new Date(now).toISOString(),
        }
      : {
          ...(search.from ? { from: search.from } : {}),
          ...(search.to ? { to: search.to } : {}),
        }),
  };
}

/** datetime-local's wall time in the viewer's zone, with no machine-zone conversions. */
export function localDateTime(iso: string | undefined, zone: string): string {
  if (!iso) return '';
  const parts = new Intl.DateTimeFormat('en-GB', {
    timeZone: zone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23',
  }).formatToParts(new Date(iso));
  const part = (key: Intl.DateTimeFormatPartTypes) =>
    parts.find((p) => p.type === key)?.value ?? '';
  return `${part('year')}-${part('month')}-${part('day')}T${part('hour')}:${part('minute')}`;
}

/** Reject skipped DST wall times; for a repeated wall time choose the earlier instant. */
export function instantFromLocal(value: string, zone: string): string | undefined {
  if (!/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}$/.test(value)) return undefined;
  const wall = Date.parse(`${value}:00Z`);
  if (!Number.isFinite(wall)) return undefined;
  const candidates = new Set<number>();
  for (const hours of [-36, 0, 36]) {
    const sample = wall + hours * 3_600_000;
    const local = localDateTime(new Date(sample).toISOString(), zone);
    const offset = Date.parse(`${local}:00Z`) - sample;
    const instant = wall - offset;
    if (localDateTime(new Date(instant).toISOString(), zone) === value) candidates.add(instant);
  }
  const earliest = Math.min(...candidates);
  return Number.isFinite(earliest) ? new Date(earliest).toISOString() : undefined;
}

export function auditDateTime(iso: string, zone: string): string {
  return new Intl.DateTimeFormat('en-GB', {
    dateStyle: 'medium',
    timeStyle: 'short',
    timeZone: zone,
  }).format(new Date(iso));
}
