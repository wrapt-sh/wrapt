/** Message builders for the five Segment Spec calls (D9). */

import type { WireConsent } from './consent.ts';
import type { GroupLookup } from './lru.ts';
import { uuidv7 } from './uuid.ts';
import type { Context, WraptContext, JsonObject, Library, Message, MessageType } from './wire.ts';

export interface MessageDefaults {
  library: Library;
  /** Defaults for `context.harness` (source, release, environment, namespace). */
  harness?: WraptContext;
  /** Defaults for the rest of `context` (the browser adds page, screen, campaign here). */
  context?: Context;
  /** Group memory for the identity of the call (see `GroupMemory.lookup`). */
  groups?: GroupLookup | undefined;
}

export interface CallInput {
  userId?: string | undefined;
  anonymousId?: string | undefined;
  event?: string | undefined;
  name?: string | undefined;
  properties?: JsonObject | undefined;
  traits?: JsonObject | undefined;
  groupId?: string | undefined;
  /** Group type for `group`, default `account`. */
  type?: string | undefined;
  previousId?: string | undefined;
  context?: Context | undefined;
  consent?: Partial<WireConsent> | undefined;
  timestamp?: string | Date | number | undefined;
  messageId?: string | undefined;
}

export interface BuildOptions {
  now?: () => number;
  /**
   * Allow a message with neither `userId` nor `anonymousId`. The browser tracker needs this for
   * cookieless (exempt) and consent-evidence messages; the edge fills the identity (D5, D7a).
   */
  allowAnonymous?: boolean;
}

function iso(t: string | Date | number | undefined, now: number): string {
  if (typeof t === 'string') return t;
  if (t === undefined) return new Date(now).toISOString();
  return new Date(t).toISOString();
}

/**
 * Builds one message. Context merge order, later wins: defaults < group memory < call context <
 * consent argument; `library` is always ours.
 */
export function buildMessage(
  type: MessageType,
  input: CallInput,
  defaults: MessageDefaults,
  opts: BuildOptions = {},
): Message {
  if (!input.userId && !input.anonymousId && !opts.allowAnonymous) {
    throw new Error(`${type}: userId or anonymousId is required`);
  }
  if (type === 'track' && !input.event) throw new Error('track: event is required');
  if (type === 'group' && !input.groupId) throw new Error('group: groupId is required');
  if (type === 'alias' && !input.previousId) throw new Error('alias: previousId is required');

  const nowMs = (opts.now || Date.now)();
  const ctx: Context = { ...defaults.context };
  if (defaults.harness) ctx.harness = { ...defaults.harness };

  const apply = (groupId: string | undefined, groups: Record<string, string> | undefined): void => {
    if (groupId !== undefined) ctx.groupId = groupId;
    if (groups) ctx.groups = { ...ctx.groups, ...groups };
  };
  const dg = defaults.groups;
  apply(dg && dg.groupId, dg && dg.groups);

  if (type === 'group' && input.groupId) {
    const gtype = input.type ?? 'account';
    apply(gtype === 'account' ? input.groupId : undefined, { [gtype]: input.groupId });
  }

  const call = input.context;
  if (call) {
    const { harness, groups, consent, ...rest } = call;
    delete rest.library; // library is always ours
    Object.assign(ctx, rest);
    if (harness) ctx.harness = { ...ctx.harness, ...harness };
    if (groups) ctx.groups = { ...ctx.groups, ...groups };
    if (consent) ctx.consent = { ...consent };
  }
  if (input.consent) ctx.consent = { ...ctx.consent, ...input.consent };
  ctx.library = { ...defaults.library };

  const m: Message = {
    type,
    messageId: input.messageId ?? uuidv7(nowMs),
    timestamp: iso(input.timestamp, nowMs),
    context: ctx,
  };
  if (input.anonymousId !== undefined) m.anonymousId = input.anonymousId;
  if (input.userId !== undefined) m.userId = input.userId;
  switch (type) {
    case 'track':
      m.event = input.event as string;
      if (input.properties !== undefined) m.properties = input.properties;
      break;
    case 'page':
      if (input.name !== undefined) m.name = input.name;
      if (input.properties !== undefined) m.properties = input.properties;
      break;
    case 'identify':
      if (input.traits !== undefined) m.traits = input.traits;
      break;
    case 'group':
      m.groupId = input.groupId as string;
      if (input.traits !== undefined) m.traits = input.traits;
      break;
    case 'alias':
      m.previousId = input.previousId as string;
      break;
  }
  return m;
}
