import type { InboxItem } from './api';

type PrimaryTarget =
  | { kind: 'none' }
  | { kind: 'custom' }
  | { kind: 'navigate'; href: string }
  | { kind: 'peek'; ref: string }
  /** A connection to reconnect; the caller looks up its scope (`useOpenConnection`). */
  | { kind: 'connection'; id: string | null };

export const CONNECTION_REAUTH = 'harness.connection_reauth';
/** A seat the provider refused: it has no subject to open, so Open goes to the Account pool. */
export const BUCKET_UNHEALTHY = 'threads.bucket_unhealthy';
const POOL_HREF = '/admin/threads.pool';
const CONNECTION_SUBJECT = /^integrations:connection:([0-9a-f-]{36})$/i;

const LONE_SURROGATE = /[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/g;

/** At most `max` UTF-16 units, cut between characters, with no lone surrogate left to encode. */
function clip(text: string, max: number): string {
  let out = '';
  for (const char of text.replace(LONE_SURROGATE, '\ufffd')) {
    if (out.length + char.length > max) break;
    out += char;
  }
  return out;
}

/** The proposal a review item asks about. It may be all the item has: something new has no subject. */
function proposalOf(item: InboxItem): string | undefined {
  return item.primary_action === 'review' &&
    (item.type_id === 'review.request' || item.type_id === 'review.apply_failed') &&
    item.source_ref?.startsWith('PC-')
    ? item.source_ref
    : undefined;
}

/** Shared by the Inbox and Home: custom renderers own their detail, other actions use shell URLs. */
export function primaryActionTarget(
  item: InboxItem,
  hasCustomRenderer: boolean,
  tasksEnabled = true,
): PrimaryTarget {
  if (item.overflow) return { kind: 'none' };
  if (item.primary_action === 'custom' && hasCustomRenderer) return { kind: 'custom' };
  if (item.type_id === BUCKET_UNHEALTHY) return { kind: 'navigate', href: POOL_HREF };
  if (item.type_id === CONNECTION_REAUTH) {
    const id = CONNECTION_SUBJECT.exec(item.subject_ref ?? '')?.[1];
    return { kind: 'connection', id: id ?? null };
  }
  // Only proposals are in the review queue: an approval a thread asks for is given in the thread.
  const proposal = proposalOf(item);
  if (proposal)
    return { kind: 'navigate', href: `/inbox/review?item=${encodeURIComponent(proposal)}` };
  const subject = item.subject_ref;
  if (!subject) return { kind: 'none' };
  const ref = encodeURIComponent(subject);
  switch (item.primary_action) {
    case 'reply':
      return { kind: 'navigate', href: `/r/${ref}#comments` };
    case 'review':
      return { kind: 'navigate', href: `/r/${ref}` };
    case 'create_task': {
      // Tasks is not enabled: there is no New task window, so the item only opens its subject.
      if (!tasksEnabled) return { kind: 'peek', ref: subject };
      // The Tasks route opens New task on `new=1`, prefilled from `title` and `from`.
      const title = clip(item.title.trim(), 200);
      return {
        kind: 'navigate',
        href: `/tasks?new=1&from=${ref}${title ? `&title=${encodeURIComponent(title)}` : ''}`,
      };
    }
    default:
      return { kind: 'peek', ref: subject };
  }
}

/** Whether the Open button of an item has nothing to open (the Inbox row and Home's Needs you). */
export function primaryActionDisabled(item: InboxItem): boolean {
  if (item.overflow) return true;
  if (item.type_id === BUCKET_UNHEALTHY) return false;
  return !(proposalOf(item) ?? item.subject_ref) && item.primary_action !== 'custom';
}

export function primaryActionLabel(item: InboxItem, tasksEnabled = true): string {
  switch (item.primary_action) {
    case 'reply':
      return 'Reply';
    case 'review':
      return 'Review';
    case 'create_task':
      return tasksEnabled ? 'Create task' : 'Open';
    default:
      return 'Open';
  }
}
