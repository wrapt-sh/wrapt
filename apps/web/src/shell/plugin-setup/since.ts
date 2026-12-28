import { ago } from '../ask/ago';

/** How long ago something arrived: "just now", "5 min ago", "yesterday". */
export function sinceText(iso: string, now: number): string {
  const text = ago(iso, now);
  if (text === 'now') return 'just now';
  return text === '' || text === 'yesterday' || text.endsWith('ago') ? text : `${text} ago`;
}
