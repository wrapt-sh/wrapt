import { ws, type WebSocketHandler } from 'msw';
import { mockState } from './state';

/**
 * The mock realtime server (ADR-0005), enough for the journeys:
 *
 * - `hello` is answered with `welcome` (carrying `mockState.feedSeq`); a `hello` with `resume`
 *   is followed by a replay of the logged changes after that `feed_seq` on the topics it
 *   subscribed;
 * - `sub` and `unsub` are tracked per connection; `ping` is answered with `pong`, which is what
 *   covers a subscription (plan D26);
 * - `commitChange` appends to the change log, advances `feed_seq` and sends the `change` frame to
 *   the connections subscribed to one of its topics (a change committed while no page is
 *   connected is only logged, and replayed at the next resumed `hello`);
 * - `emitFrame` pushes any server frame to every connection (tests build `resync`/`error`).
 *
 * `ws.link` needs an absolute URL, so it is built from the page's origin.
 */
const origin = typeof location === 'undefined' ? 'http://localhost' : location.origin;
const link = ws.link(`${origin.replace(/^http/, 'ws')}/api/v1/ws`);

type Client = Parameters<Parameters<typeof link.addEventListener<'connection'>>[1]>[0]['client'];

interface Connection {
  client: Client;
  /** Subscription id to topic. */
  subs: Map<string, string>;
}

interface HelloRecord {
  client: string;
  resume?: { feed_seq: number };
  topics: string[];
}

export interface LoggedChange {
  feed_seq: number;
  topics: string[];
  frame: Record<string, unknown>;
}

const connections = new Set<Connection>();
const changeLog: LoggedChange[] = [];
/** Read-only snapshots for handler tests: includes topic routing as well as the wire frame. */
export function recordedMockChanges(): readonly LoggedChange[] {
  return structuredClone(changeLog);
}
/** Every `hello` the server received, in order. */
export const hellos: HelloRecord[] = [];
/** Every `sub` topic received after a `hello`, in order. */
export const subTopics: string[] = [];

/**
 * Persisted channel streams (ADR-0005 `chunk` frames with an `offset`): what a `sub` with `from`
 * replays. A mock module that owns a stream (Threads) fills it with `appendStream`; it is cleared
 * with the rest of the realtime state, and the module seeds it again from its own reset.
 */
const streams = new Map<string, { offset: number; data: unknown }[]>();

/** The chunks of a persisted stream, for tests. */
export function recordedStream(topic: string): readonly { offset: number; data: unknown }[] {
  return structuredClone(streams.get(topic) ?? []);
}

/** The server inlines a chunk up to this size; above it the frame carries a pointer (ADR-0005). */
export const CHUNK_INLINE_LIMIT = 7500;

/** The `data` of a chunk frame: the payload, or `{channel, offset, len}` when it is too large. */
function chunkData(topic: string, offset: number, data: unknown): unknown {
  const len = JSON.stringify(data).length;
  return len > CHUNK_INLINE_LIMIT ? { channel: topic.replace(/^channel:/, ''), offset, len } : data;
}

/** Forgets the recorded hellos, the change log and the persisted streams (tests, between journeys). */
export function resetMockRealtime(): void {
  hellos.length = 0;
  subTopics.length = 0;
  changeLog.length = 0;
  streams.clear();
}

function parse(data: unknown): Record<string, unknown> | undefined {
  try {
    const value: unknown = JSON.parse(typeof data === 'string' ? data : '');
    return typeof value === 'object' && value !== null
      ? (value as Record<string, unknown>)
      : undefined;
  } catch {
    return undefined;
  }
}

/** Sends the persisted chunks of `topic` from `from` (inclusive) to one subscription. */
function replayStream(connection: Connection, id: string, topic: string, from: number): void {
  for (const chunk of streams.get(topic) ?? []) {
    if (chunk.offset < from) continue;
    connection.client.send(
      JSON.stringify({
        t: 'chunk',
        sub: id,
        offset: chunk.offset,
        data: chunkData(topic, chunk.offset, chunk.data),
      }),
    );
  }
}

function idsFor(connection: Connection, topics: readonly string[]): string[] {
  return [...connection.subs].filter(([, t]) => topics.includes(t)).map(([id]) => id);
}

const handler = link.addEventListener('connection', ({ client }) => {
  const connection: Connection = { client, subs: new Map() };
  connections.add(connection);
  client.addEventListener('close', () => {
    connections.delete(connection);
  });
  client.addEventListener('message', (event) => {
    const frame = parse(event.data);
    if (!frame) return;
    if (frame.t === 'hello') {
      const subs = (frame.subs as { id: string; topic: string; from?: number }[] | undefined) ?? [];
      connection.subs.clear();
      for (const s of subs) connection.subs.set(s.id, s.topic);
      const resume = frame.resume as { feed_seq: number } | undefined;
      hellos.push({
        client: String(frame.client),
        ...(resume ? { resume } : {}),
        topics: subs.map((s) => s.topic),
      });
      client.send(
        JSON.stringify({
          t: 'welcome',
          session: 'mock-socket-session',
          server_version: '2026.10.23+mock',
          min_client_version: '2026.10.01',
          feed_seq: mockState.feedSeq,
        }),
      );
      for (const s of subs)
        if (typeof s.from === 'number') replayStream(connection, s.id, s.topic, s.from);
      if (resume) {
        // ADR-0005: replay the matching changes since the resume point, after the welcome.
        for (const logged of changeLog) {
          if (logged.feed_seq <= resume.feed_seq) continue;
          const ids = idsFor(connection, logged.topics);
          if (ids.length > 0) client.send(JSON.stringify({ ...logged.frame, subs: ids }));
        }
      }
    } else if (frame.t === 'sub') {
      connection.subs.set(String(frame.id), String(frame.topic));
      subTopics.push(String(frame.topic));
      if (typeof frame.from === 'number')
        replayStream(connection, String(frame.id), String(frame.topic), frame.from);
    } else if (frame.t === 'unsub') {
      connection.subs.delete(String(frame.id));
    } else if (frame.t === 'ping') {
      client.send(JSON.stringify({ t: 'pong' }));
    }
  });
});

/** Sends a server frame to every connected mock socket. */
export function emitFrame(frame: { t: string } & Record<string, unknown>): void {
  link.broadcast(JSON.stringify(frame));
}

/** Kind-only invalidation notices are not feed changes and are never replayed. */
export function emitNotify(
  topic: string,
  frame: { kind: string; t?: 'notify'; ref?: string; id?: string },
): void {
  for (const connection of connections) {
    for (const sub of idsFor(connection, [topic]))
      connection.client.send(JSON.stringify({ ...frame, t: 'notify', sub }));
  }
}

/** The subscription ids the connected sockets hold for `topic` (to address `resync`/`error`). */
export function subIdsFor(topic: string): string[] {
  return [...connections].flatMap((c) => idsFor(c, [topic]));
}

/** Topics the connected sockets are subscribed to. */
export function subscribedTopics(): string[] {
  return [...connections].flatMap((c) => [...c.subs.values()]);
}

/** How many sockets are connected. */
export function connectionCount(): number {
  return connections.size;
}

/**
 * Sends a `chunk` frame to the subscribers of `topic` without keeping it (an ephemeral stream such
 * as `channel:thread:TH-1/delta`). Data over `CHUNK_INLINE_LIMIT` goes out as a pointer.
 */
export function emitChunk(topic: string, offset: number, data: unknown): void {
  for (const connection of connections) {
    for (const sub of idsFor(connection, [topic]))
      connection.client.send(
        JSON.stringify({ t: 'chunk', sub, offset, data: chunkData(topic, offset, data) }),
      );
  }
}

/** Appends a chunk to a persisted stream (replayed on `sub.from`) and sends it live. */
export function appendStream(topic: string, offset: number, data: unknown): void {
  const log = streams.get(topic) ?? [];
  log.push({ offset, data });
  streams.set(topic, log);
  emitChunk(topic, offset, data);
}

/** Replaces a persisted stream without sending anything (a module seeding its state). */
export function seedStream(topic: string, chunks: readonly { offset: number; data: unknown }[]) {
  streams.set(topic, [...chunks]);
}

/**
 * Commits a change: `feed_seq` advances, the change is logged for replay and sent to the
 * subscribers of `topics`. `frame` carries the ADR-0005 fields without `subs` and `feed_seq`.
 */
export function commitChange(
  topics: readonly string[],
  frame: { ref: string; op?: string; event_type?: string } & Record<string, unknown>,
): number {
  mockState.feedSeq += 1;
  const full = {
    t: 'change',
    event_type: 'product.widget.updated',
    op: 'updated',
    event_id: `ev-${String(mockState.feedSeq)}`,
    at: new Date().toISOString(),
    actor: { type: 'user', user_id: '0192f3a0-0000-7000-8000-000000000002' },
    ...frame,
    feed_seq: mockState.feedSeq,
  };
  changeLog.push({ feed_seq: mockState.feedSeq, topics: [...topics], frame: full });
  for (const connection of connections) {
    const ids = idsFor(connection, topics);
    if (ids.length > 0) connection.client.send(JSON.stringify({ ...full, subs: ids }));
  }
  return mockState.feedSeq;
}

export const wsHandlers: WebSocketHandler[] = [handler];
