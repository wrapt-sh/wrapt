/** Topic names (ADR-0005 "Topics", names are exact) and their parser. */

/** A topic name. */
export type Topic = string;

/** `user:me`. */
export const USER_TOPIC: Topic = 'user:me';

export const entityTopic = (ref: string): Topic => `entity:${ref}`;
export const collectionTopic = (name: string): Topic => `collection:${name}`;
export const linksTopic = (ref: string): Topic => `links:${ref}`;
/** `activity:home` without a ref, else `activity:<ref>`. */
export const activityTopic = (ref?: string): Topic => `activity:${ref ?? 'home'}`;
export const presenceTopic = (ref: string): Topic => `presence:${ref}`;
/** `project:<slug>`: registry changes of one project (members and workspace admins; ADR-0112). */
export const projectTopic = (slug: string): Topic => `project:${slug}`;
/** `channel:<kind>:<ref>/<stream>`; operations have no stream (`channel:operation:<id>`). */
export const channelTopic = (kind: string, ref: string, stream?: string): Topic =>
  stream === undefined ? `channel:${kind}:${ref}` : `channel:${kind}:${ref}/${stream}`;

/** A topic read back. */
export type ParsedTopic =
  | { type: 'entity'; ref: string }
  | { type: 'collection'; name: string }
  | { type: 'links'; ref: string }
  | { type: 'user' }
  | { type: 'activity'; ref?: string }
  | { type: 'presence'; ref: string }
  | { type: 'project'; slug: string }
  | { type: 'channel'; kind: string; ref: string; stream?: string };

/** A project slug (`^[a-z][a-z0-9-]{1,39}$`, ADR-0112) or a lower-case hyphenated UUID. */
const PROJECT_KEY =
  /^(?:[a-z][a-z0-9-]{1,39}|[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})$/;

/** Parses a topic name; `undefined` for anything that is not an ADR-0005 topic. */
export function parseTopic(topic: Topic): ParsedTopic | undefined {
  const i = topic.indexOf(':');
  if (i <= 0) return undefined;
  const head = topic.slice(0, i);
  const rest = topic.slice(i + 1);
  if (rest === '') return undefined;
  switch (head) {
    case 'entity':
      return { type: 'entity', ref: rest };
    case 'collection':
      return { type: 'collection', name: rest };
    case 'links':
      return { type: 'links', ref: rest };
    case 'presence':
      return { type: 'presence', ref: rest };
    case 'project':
      return PROJECT_KEY.test(rest) ? { type: 'project', slug: rest } : undefined;
    case 'user':
      return rest === 'me' ? { type: 'user' } : undefined;
    case 'activity':
      return rest === 'home' ? { type: 'activity' } : { type: 'activity', ref: rest };
    case 'channel': {
      const j = rest.indexOf(':');
      if (j <= 0) return undefined;
      const kind = rest.slice(0, j);
      const body = rest.slice(j + 1);
      if (body === '') return undefined;
      const k = body.lastIndexOf('/');
      if (k < 0) return { type: 'channel', kind, ref: body };
      const ref = body.slice(0, k);
      const stream = body.slice(k + 1);
      return ref === '' || stream === '' ? undefined : { type: 'channel', kind, ref, stream };
    }
    default:
      return undefined;
  }
}
