import type { EventStatus } from '../types';
import { TAG } from './ChangesParts';

export const EVENT_STATUS_TEXT: Record<EventStatus, string> = {
  draft: 'Draft',
  active: 'Active',
  deprecated: 'Deprecated',
  blocked: 'Blocked',
};

/** The registry status as the `.tag` of the mockup's tables; an event the registry lacks says so. */
export function EventStatusTag({ status }: { status: EventStatus | null | undefined }) {
  return <span className={TAG}>{status ? EVENT_STATUS_TEXT[status] : 'Not in the registry'}</span>;
}

/** `acme/signup_completed`: the URL value of an event (`?event=`). */
export const eventParam = (e: { namespace: string; event: string }): string =>
  `${e.namespace}/${e.event}`;

export function parseEvent(
  value: string | undefined,
): { namespace: string; name: string } | undefined {
  if (!value) return undefined;
  const at = value.indexOf('/');
  if (at < 1 || at === value.length - 1) return undefined;
  return { namespace: value.slice(0, at), name: value.slice(at + 1) };
}

export const when = (iso: string | null | undefined): string =>
  iso
    ? new Date(iso).toLocaleDateString('en-US', {
        timeZone: 'UTC',
        month: 'short',
        day: 'numeric',
        year: 'numeric',
      })
    : '–';
