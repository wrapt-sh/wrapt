const MINUTE = 60_000;
const HOUR = 60 * MINUTE;
const DAY = 24 * HOUR;

/**
 * How long ago a question was asked, as the mockup's recent questions say it (`LP_RECENT`): "now",
 * "5 min", "2 h", "yesterday", then "3 days ago".
 */
export function ago(iso: string, now: number): string {
  const at = Date.parse(iso);
  if (Number.isNaN(at)) return '';
  const age = Math.max(0, now - at);
  if (age < MINUTE) return 'now';
  if (age < HOUR) return `${String(Math.floor(age / MINUTE))} min`;
  if (age < DAY) return `${String(Math.floor(age / HOUR))} h`;
  if (age < 2 * DAY) return 'yesterday';
  return `${String(Math.floor(age / DAY))} days ago`;
}
