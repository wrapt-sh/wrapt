/** Frame builders: fill the ADR-0005 fields so tests only name what they care about. */
import type {
  ChangeFrame,
  ChunkFrame,
  ErrorFrame,
  GapFrame,
  NotifyFrame,
  PongFrame,
  ReconnectFrame,
  ResyncFrame,
  ServerFrame,
  ServerPresenceFrame,
  SystemFrame,
  WelcomeFrame,
} from '../protocol.ts';

type Over<T> = Partial<T>;

export function welcomeFrame(o: Over<WelcomeFrame> = {}): WelcomeFrame {
  return {
    t: 'welcome',
    session: 'sess-1',
    server_version: '2026.10.23+aaaaaa',
    min_client_version: '2026.10.14',
    feed_seq: 100,
    ...o,
  };
}

/** `ref` is required; `version` defaults to 2, `subs` to `['s1']`. */
export function changeFrame(o: Over<ChangeFrame> & { ref: string }): ChangeFrame {
  return {
    t: 'change',
    subs: ['s1'],
    event_type: 'tasks.task.updated',
    op: 'updated',
    version: 2,
    feed_seq: 101,
    event_id: 'ev-1',
    at: '2026-10-23T10:00:00.000Z',
    actor: { type: 'user', user_id: 'user-maya' },
    ...o,
  };
}

export function linkChangeFrame(o: Over<ChangeFrame> & { ref: string }): ChangeFrame {
  return changeFrame({ event_type: 'graph.link.created', op: 'created', ...o });
}

export function notifyFrame(o: Over<NotifyFrame> = {}): NotifyFrame {
  return { t: 'notify', sub: 's1', kind: 'inbox.item.created', ...o };
}

export function chunkFrame(o: Over<ChunkFrame> = {}): ChunkFrame {
  return { t: 'chunk', sub: 's1', offset: 1, data: { kind: 'message', text: 'hello' }, ...o };
}

export function gapFrame(o: Over<GapFrame> = {}): GapFrame {
  return { t: 'gap', sub: 's1', from: 1, to: 2, ...o };
}

export function presenceFrame(o: Over<ServerPresenceFrame> = {}): ServerPresenceFrame {
  return { t: 'presence', location: 'T-205', users: [], ...o };
}

export function resyncFrame(o: Over<ResyncFrame> = {}): ResyncFrame {
  return { t: 'resync', reason: 'acl_changed', ...o };
}

export function releaseFrame(
  o: Partial<Extract<SystemFrame, { kind: 'release' }>> = {},
): SystemFrame {
  return {
    t: 'system',
    kind: 'release',
    server_version: '2026.10.24+bbbbbb',
    min_client_version: '2026.10.14',
    ...o,
  };
}

export function maintenanceFrame(
  o: Partial<Extract<SystemFrame, { kind: 'maintenance' }>> = {},
): SystemFrame {
  return { t: 'system', kind: 'maintenance', read_only: true, ...o };
}

export function moveFrame(o: Partial<Extract<SystemFrame, { kind: 'move' }>> = {}): SystemFrame {
  return { t: 'system', kind: 'move', state: 'moving', ...o };
}

export function reconnectFrame(afterMs = 1000): ReconnectFrame {
  return { t: 'reconnect', after_ms: afterMs };
}

export function errorFrame(o: Over<ErrorFrame> = {}): ErrorFrame {
  return { t: 'error', code: 'forbidden', ...o };
}

export function pongFrame(): PongFrame {
  return { t: 'pong' };
}

export type { ServerFrame };
