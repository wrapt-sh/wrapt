/**
 * The realtime wire protocol (ADR-0005, the protocol of record), hand-typed until KR8's
 * `xtask ws-schema` generates `schema.ts` (plan D11). Field names are exactly ADR-0005's.
 */

/** Close code: the session ended (revoked, expired, user deactivated). Do not reconnect. */
export const CLOSE_AUTH_ENDED = 4401;
/** Close code: the server closed a slow consumer. Reconnect and resume. */
export const CLOSE_SLOW_CONSUMER = 4008;
/** Close code: the server is restarting. Reconnect and resume. */
export const CLOSE_RESTART = 1012;

/** Limits of ADR-0005. */
export const MAX_SUBSCRIPTIONS = 200;

/** The verb of the event type (ADR-0005 "Change feed delivery"). */
export type ChangeOp = 'created' | 'updated' | 'archived' | 'restored' | 'deleted' | 'merged';

const OPS: ReadonlySet<string> = new Set([
  'created',
  'updated',
  'archived',
  'restored',
  'deleted',
  'merged',
]);

/** Who made a change. */
export interface Actor {
  type: string;
  user_id?: string;
  agent?: { kind: string; ref?: string };
}

/** One entry of `hello.subs`, and the body of `sub`. */
export interface SubSpec {
  id: string;
  topic: string;
  from?: number;
}

// Client to server.
export interface HelloFrame {
  t: 'hello';
  client: string;
  resume?: { feed_seq: number };
  subs: SubSpec[];
}
export interface SubFrame {
  t: 'sub';
  id: string;
  topic: string;
  from?: number;
}
export interface UnsubFrame {
  t: 'unsub';
  id: string;
}
export interface ClientPresenceFrame {
  t: 'presence';
  location: string;
  state: string;
}
export interface PingFrame {
  t: 'ping';
}
export type ClientFrame = HelloFrame | SubFrame | UnsubFrame | ClientPresenceFrame | PingFrame;

// Server to client.
export interface WelcomeFrame {
  t: 'welcome';
  session: string;
  server_version: string;
  min_client_version: string;
  feed_seq: number;
}
export interface ChangeFrame {
  t: 'change';
  subs: string[];
  ref: string;
  event_type: string;
  op: ChangeOp;
  version?: number;
  fields?: string[];
  actor?: Actor;
  at?: string;
  feed_seq: number;
  event_id?: string;
  causation_id?: string;
  /** The `Idempotency-Key` of the request that caused the change (ADR-0004). */
  client_key?: string;
  /** Inline snapshot of types registered `realtime_inline` (at most 4 KB). */
  data?: unknown;
}
export interface NotifyFrame {
  t: 'notify';
  sub: string;
  kind: string;
  ref?: string;
  id?: string;
}
export interface ChunkFrame {
  t: 'chunk';
  sub: string;
  offset: number;
  data: unknown;
}
export interface GapFrame {
  t: 'gap';
  sub: string;
  from: number;
  to: number;
}
export interface PresenceEntry {
  user_id: string;
  state: string;
}
export interface ServerPresenceFrame {
  t: 'presence';
  location: string;
  users: PresenceEntry[];
}
export interface ResyncFrame {
  t: 'resync';
  subs?: string[];
  reason: string;
}
export interface ReleaseSystemFrame {
  t: 'system';
  kind: 'release';
  server_version: string;
  min_client_version: string;
}
/** Fields provisional until KR8's schema (plan D21). */
export interface MaintenanceSystemFrame {
  t: 'system';
  kind: 'maintenance';
  read_only: boolean;
  message?: string;
}
/** The state of a move of the instance to another server (OV4f, plan D2). */
export interface MoveSystemFrame {
  t: 'system';
  kind: 'move';
  /** `normal`, `moving` or `moved`. */
  state: string;
  /** The new origin once moved. */
  moved_to?: string;
}
export type SystemFrame = ReleaseSystemFrame | MaintenanceSystemFrame | MoveSystemFrame;
export interface ReconnectFrame {
  t: 'reconnect';
  after_ms: number;
}
export interface ErrorFrame {
  t: 'error';
  sub?: string;
  code: string;
  message?: string;
}
export interface PongFrame {
  t: 'pong';
}
export type ServerFrame =
  | WelcomeFrame
  | ChangeFrame
  | NotifyFrame
  | ChunkFrame
  | GapFrame
  | ServerPresenceFrame
  | ResyncFrame
  | SystemFrame
  | ReconnectFrame
  | ErrorFrame
  | PongFrame;

/** `t` of a server frame. */
export type ServerFrameType = ServerFrame['t'];
/** The frame of a given `t`. */
export type ServerFrameOf<T extends ServerFrameType> = Extract<ServerFrame, { t: T }>;

/** Outcome of `parseServerFrameResult`. */
export type ParseResult =
  { ok: true; frame: ServerFrame } | { ok: false; reason: 'malformed' | 'unknown' };

type Obj = Record<string, unknown>;

const isObj = (v: unknown): v is Obj => typeof v === 'object' && v !== null && !Array.isArray(v);
const isStr = (v: unknown): v is string => typeof v === 'string';
const isNum = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const isStrArray = (v: unknown): v is string[] => Array.isArray(v) && v.every(isStr);
const optStr = (v: unknown): boolean => v === undefined || isStr(v);

/** Copies the present, defined optional keys. */
function pick<K extends string>(o: Obj, keys: readonly K[]): { [P in K]?: unknown } {
  const out: Obj = {};
  for (const k of keys) if (o[k] !== undefined) out[k] = o[k];
  return out as { [P in K]?: unknown };
}

function parseObject(o: Obj): ServerFrame | 'malformed' | 'unknown' {
  const bad = 'malformed';
  switch (o.t) {
    case 'welcome':
      return isStr(o.session) &&
        isStr(o.server_version) &&
        isStr(o.min_client_version) &&
        isNum(o.feed_seq)
        ? {
            t: 'welcome',
            session: o.session,
            server_version: o.server_version,
            min_client_version: o.min_client_version,
            feed_seq: o.feed_seq,
          }
        : bad;
    case 'change': {
      if (
        !isStrArray(o.subs) ||
        !isStr(o.ref) ||
        !isStr(o.event_type) ||
        !isStr(o.op) ||
        !isNum(o.feed_seq)
      )
        return bad;
      if (o.version !== undefined && !isNum(o.version)) return bad;
      if (o.fields !== undefined && !isStrArray(o.fields)) return bad;
      if (o.actor !== undefined && !isObj(o.actor)) return bad;
      for (const k of ['at', 'event_id', 'causation_id', 'client_key'])
        if (!optStr(o[k])) return bad;
      return {
        t: 'change',
        subs: o.subs,
        ref: o.ref,
        event_type: o.event_type,
        op: OPS.has(o.op) ? (o.op as ChangeOp) : 'updated',
        feed_seq: o.feed_seq,
        ...(pick(o, [
          'version',
          'fields',
          'actor',
          'at',
          'event_id',
          'causation_id',
          'client_key',
          'data',
        ]) as object),
      };
    }
    case 'notify':
      return isStr(o.sub) && isStr(o.kind) && optStr(o.ref) && optStr(o.id)
        ? { t: 'notify', sub: o.sub, kind: o.kind, ...(pick(o, ['ref', 'id']) as object) }
        : bad;
    case 'chunk':
      return isStr(o.sub) && isNum(o.offset) && 'data' in o
        ? { t: 'chunk', sub: o.sub, offset: o.offset, data: o.data }
        : bad;
    case 'gap':
      return isStr(o.sub) && isNum(o.from) && isNum(o.to)
        ? { t: 'gap', sub: o.sub, from: o.from, to: o.to }
        : bad;
    case 'presence':
      return isStr(o.location) &&
        Array.isArray(o.users) &&
        o.users.every((u) => isObj(u) && isStr(u.user_id) && isStr(u.state))
        ? { t: 'presence', location: o.location, users: o.users as PresenceEntry[] }
        : bad;
    case 'resync':
      if (!isStr(o.reason) || (o.subs !== undefined && !isStrArray(o.subs))) return bad;
      return { t: 'resync', reason: o.reason, ...(pick(o, ['subs']) as object) };
    case 'system':
      if (o.kind === 'release')
        return isStr(o.server_version) && isStr(o.min_client_version)
          ? {
              t: 'system',
              kind: 'release',
              server_version: o.server_version,
              min_client_version: o.min_client_version,
            }
          : bad;
      if (o.kind === 'maintenance')
        return typeof o.read_only === 'boolean' && optStr(o.message)
          ? {
              t: 'system',
              kind: 'maintenance',
              read_only: o.read_only,
              ...(pick(o, ['message']) as object),
            }
          : bad;
      if (o.kind === 'move')
        return isStr(o.state) && optStr(o.moved_to)
          ? {
              t: 'system',
              kind: 'move',
              state: o.state,
              ...(pick(o, ['moved_to']) as object),
            }
          : bad;
      return 'unknown';
    case 'reconnect':
      return isNum(o.after_ms) ? { t: 'reconnect', after_ms: o.after_ms } : bad;
    case 'error':
      return isStr(o.code) && optStr(o.sub) && optStr(o.message)
        ? { t: 'error', code: o.code, ...(pick(o, ['sub', 'message']) as object) }
        : bad;
    case 'pong':
      return { t: 'pong' };
    default:
      return isStr(o.t) ? 'unknown' : bad;
  }
}

/** Parses a text frame, telling malformed frames (counted by the client) from unknown types. */
export function parseServerFrameResult(text: string): ParseResult {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return { ok: false, reason: 'malformed' };
  }
  if (!isObj(value)) return { ok: false, reason: 'malformed' };
  const r = parseObject(value);
  return typeof r === 'string' ? { ok: false, reason: r } : { ok: true, frame: r };
}

/** Parses a text frame; `null` for malformed frames and unknown types (both are dropped). */
export function parseServerFrame(text: string): ServerFrame | null {
  const r = parseServerFrameResult(text);
  return r.ok ? r.frame : null;
}
