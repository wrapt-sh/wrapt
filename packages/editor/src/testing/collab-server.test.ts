import { applyAwarenessUpdate, Awareness, encodeAwarenessUpdate } from 'y-protocols/awareness';
import * as Y from 'yjs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { XML_FIELD } from '../collab/ydoc.ts';
import {
  decodeFrame,
  decodeServerControl,
  decodeSyncMessage,
  encodeControl,
  encodeFrame,
  encodeSyncMessage,
  type ServerControl,
} from '../provider/frames.ts';
import { createCollabTestServer, type CollabTestServer } from './collab-server.ts';

const NOTE = '0198f0a0-1b2c-7d3e-8f40-516273849a0b';
const EMPTY = { type: 'doc', content: [{ type: 'paragraph' }] };

/** A bare protocol client over the test socket: answers the server's SyncStep1 like a writable join. */
function connect(server: CollabTestServer, userId: string, options: { answer?: boolean } = {}) {
  const Socket = server.socketFactory(userId);
  const ws = new Socket('ws://collab.example/api/v1/collab');
  ws.binaryType = 'arraybuffer';
  const doc = new Y.Doc();
  const awareness = new Awareness(doc);
  const controls: ServerControl[] = [];
  const awarenessFrames: Uint8Array[] = [];
  const closes: number[] = [];
  const answer = options.answer ?? true;
  const send = (kind: 'sync' | 'awareness' | 'control', payload: Uint8Array): void => {
    ws.send(encodeFrame(kind, NOTE, payload));
  };
  ws.onclose = (event) => {
    closes.push(event.code);
  };
  ws.onmessage = (event) => {
    const frame = decodeFrame(new Uint8Array(event.data as ArrayBuffer));
    if (frame.kind === 'control') controls.push(decodeServerControl(frame.payload));
    else if (frame.kind === 'awareness') {
      awarenessFrames.push(frame.payload);
      applyAwarenessUpdate(awareness, frame.payload, 'server');
    } else {
      const message = decodeSyncMessage(frame.payload);
      if (message.type === 'step1' && answer) {
        send(
          'sync',
          encodeSyncMessage({ type: 'step2', data: Y.encodeStateAsUpdate(doc, message.data) }),
        );
      } else if (message.type !== 'step1') Y.applyUpdate(doc, message.data, 'server');
    }
  };
  return {
    ws,
    doc,
    awareness,
    controls,
    awarenessFrames,
    closes,
    join: () => {
      send('control', encodeControl({ t: 'join' }));
    },
    leave: () => {
      send('control', encodeControl({ t: 'leave' }));
    },
    step1: () => {
      send('sync', encodeSyncMessage({ type: 'step1', data: Y.encodeStateVector(doc) }));
    },
    sendUpdate: (update: Uint8Array) => {
      send('sync', encodeSyncMessage({ type: 'update', data: update }));
    },
    sendStep2: () => {
      send('sync', encodeSyncMessage({ type: 'step2', data: Y.encodeStateAsUpdate(doc) }));
    },
    sendAwareness: (payload: Uint8Array) => {
      send('awareness', payload);
    },
    text: () => doc.getText('t').toJSON(),
    type: (text: string, at?: number) => {
      const t = doc.getText('t');
      t.insert(at ?? t.length, text);
    },
  };
}

let server: CollabTestServer;

beforeEach(() => {
  vi.useFakeTimers();
  server = createCollabTestServer({ acks: 'auto', flushMs: 100 });
  server.seed(NOTE, EMPTY);
});
afterEach(() => {
  server.dispose();
  vi.useRealTimers();
});

async function joined(userId: string, options?: { answer?: boolean }) {
  const client = connect(server, userId, options);
  await server.settle(); // the socket opens
  client.join();
  client.step1();
  await server.settle();
  return client;
}

describe('collab test server: sync', () => {
  it('seeds a document from ProseMirror JSON', () => {
    const fragment = server.doc(NOTE).getXmlFragment(XML_FIELD);
    expect(fragment.length).toBe(1);
  });

  it('answers join with joined, its SyncStep1 and then the SyncStep2 to the client SyncStep1', async () => {
    server.setRole(NOTE, 'maya', 'editor');
    const maya = await joined('maya');
    expect(maya.controls[0]).toEqual({
      t: 'joined',
      role: 'editor',
      read_only: false,
      doc_version: 0,
    });
    expect(maya.doc.getXmlFragment(XML_FIELD).length).toBe(1);
  });

  it('converges two raw clients through the server', async () => {
    const maya = await joined('maya');
    const tom = await joined('tom');
    maya.type('hello');
    maya.sendUpdate(Y.encodeStateAsUpdate(maya.doc));
    await server.settle();
    expect(tom.text()).toBe('hello');
    tom.type(' world');
    tom.sendUpdate(Y.encodeStateAsUpdate(tom.doc));
    await server.settle();
    expect(maya.text()).toBe('hello world');
    expect(server.doc(NOTE).getText('t').toJSON()).toBe('hello world');
  });

  it('sends the current state to a later joiner', async () => {
    const maya = await joined('maya');
    maya.type('early');
    maya.sendUpdate(Y.encodeStateAsUpdate(maya.doc));
    await server.settle();
    const tom = await joined('tom');
    expect(tom.text()).toBe('early');
  });

  it('closes a join to an unknown note with not_found and to a removed user with removed', async () => {
    const other = '0198f0a0-0000-7000-8000-000000000002';
    const ws = new (server.socketFactory('maya'))('ws://collab.example');
    const controls: ServerControl[] = [];
    ws.onmessage = (event) => {
      controls.push(
        decodeServerControl(decodeFrame(new Uint8Array(event.data as ArrayBuffer)).payload),
      );
    };
    await server.settle();
    ws.send(encodeFrame('control', other, encodeControl({ t: 'join' })));
    await server.settle();
    expect(controls).toEqual([{ t: 'closed', reason: 'not_found' }]);

    server.setRole(NOTE, 'tom', null);
    const tom = connect(server, 'tom');
    await server.settle();
    tom.join();
    await server.settle();
    expect(tom.controls).toEqual([{ t: 'closed', reason: 'removed' }]);
  });
});

describe('collab test server: read-only sessions', () => {
  beforeEach(() => {
    server.setRole(NOTE, 'viewer1', 'viewer');
    server.setRole(NOTE, 'commenter1', 'commenter');
  });

  it('joins viewers and commenters read-only', async () => {
    const viewer = await joined('viewer1');
    const commenter = await joined('commenter1');
    expect(viewer.controls[0]).toMatchObject({ t: 'joined', role: 'viewer', read_only: true });
    expect(commenter.controls[0]).toMatchObject({
      t: 'joined',
      role: 'commenter',
      read_only: true,
    });
  });

  it('answers their SyncStep1, drops their SyncStep2 and Update frames, and still relays to them', async () => {
    const viewer = await joined('viewer1', { answer: false });
    viewer.type('sneaky');
    viewer.sendStep2();
    viewer.sendUpdate(Y.encodeStateAsUpdate(viewer.doc));
    await server.settle();
    await vi.advanceTimersByTimeAsync(500);
    expect(server.doc(NOTE).getText('t').toJSON()).toBe('');
    const writes = server.received.filter(
      (f) => f.userId === 'viewer1' && f.kind === 'sync' && f.sync !== 'step1',
    );
    expect(writes).toHaveLength(2);
    expect(writes.every((f) => f.dropped)).toBe(true);
    expect(server.received.some((f) => f.sync === 'step1' && f.userId === 'viewer1')).toBe(true);

    const maya = await joined('maya');
    maya.type('real');
    maya.sendUpdate(Y.encodeStateAsUpdate(maya.doc));
    await server.settle();
    expect(viewer.doc.getText('t').toJSON()).toContain('real'); // plus its own local text
  });

  it('re-evaluates on setRole and ends the session when the role is removed', async () => {
    const viewer = await joined('viewer1');
    server.setRole(NOTE, 'viewer1', 'editor');
    await server.settle();
    expect(viewer.controls.at(-1)).toMatchObject({ t: 'joined', role: 'editor', read_only: false });
    server.setRole(NOTE, 'viewer1', 'viewer');
    await server.settle();
    expect(viewer.controls.slice(-2)).toMatchObject([
      { t: 'joined', role: 'viewer', read_only: true },
      { t: 'read_only', reason: 'role' },
    ]);
    server.setRole(NOTE, 'viewer1', null);
    await server.settle();
    expect(viewer.controls.at(-1)).toEqual({ t: 'closed', reason: 'removed' });
  });
});

describe('collab test server: acknowledgements', () => {
  it('numbers SyncStep2 and Update frames per join and acknowledges after flushMs', async () => {
    const maya = await joined('maya');
    expect(server.frameCount(NOTE, 'maya')).toBe(1); // the SyncStep2 answering the server's SyncStep1
    maya.type('a');
    maya.sendUpdate(Y.encodeStateAsUpdate(maya.doc));
    await server.settle();
    expect(server.frameCount(NOTE, 'maya')).toBe(2);
    expect(maya.controls.some((c) => c.t === 'persisted')).toBe(false);
    await vi.advanceTimersByTimeAsync(99);
    expect(maya.controls.some((c) => c.t === 'persisted')).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    expect(maya.controls.filter((c) => c.t === 'persisted')).toEqual([{ t: 'persisted', upto: 2 }]);
  });

  it('starts the count again with each join', async () => {
    const maya = await joined('maya');
    maya.leave();
    await server.settle();
    maya.join();
    maya.step1();
    await server.settle();
    expect(server.frameCount(NOTE, 'maya')).toBe(1);
  });

  it('acknowledges only on demand in manual mode, up to a chosen frame', async () => {
    server.dispose();
    server = createCollabTestServer({ acks: 'manual' });
    server.seed(NOTE, EMPTY);
    const maya = await joined('maya');
    maya.type('a');
    maya.sendUpdate(Y.encodeStateAsUpdate(maya.doc));
    maya.type('b');
    maya.sendUpdate(Y.encodeStateAsUpdate(maya.doc));
    await server.settle();
    await vi.advanceTimersByTimeAsync(10_000);
    expect(maya.controls.some((c) => c.t === 'persisted')).toBe(false);
    server.ack(NOTE, 'maya', 2);
    await server.settle();
    expect(maya.controls.filter((c) => c.t === 'persisted')).toEqual([{ t: 'persisted', upto: 2 }]);
    server.ack(NOTE, 'maya');
    await server.settle();
    expect(maya.controls.at(-1)).toEqual({ t: 'persisted', upto: 3 });
  });
});

describe('collab test server: awareness', () => {
  const stateFrame = (clientId: number, userId: string): Uint8Array => {
    const doc = new Y.Doc();
    doc.clientID = clientId;
    const awareness = new Awareness(doc);
    awareness.setLocalState({ user: { id: userId, name: userId } });
    const update = encodeAwarenessUpdate(awareness, [clientId]);
    awareness.destroy();
    return update;
  };

  it('relays a state whose user id is the session user and drops a spoofed one', async () => {
    const maya = await joined('maya');
    const tom = await joined('tom');
    maya.sendAwareness(stateFrame(11, 'maya'));
    maya.sendAwareness(stateFrame(12, 'someone-else'));
    await server.settle();
    expect([...tom.awareness.getStates().keys()].filter((id) => id !== tom.doc.clientID)).toEqual([
      11,
    ]);
  });

  it('gives a late joiner the current states and removes them when the session leaves', async () => {
    const maya = await joined('maya');
    maya.sendAwareness(stateFrame(11, 'maya'));
    await server.settle();
    const tom = await joined('tom');
    expect(tom.awareness.getStates().get(11)).toMatchObject({ user: { id: 'maya' } });
    maya.leave();
    await server.settle();
    expect(tom.awareness.getStates().has(11)).toBe(false);
  });

  it('injects a synthetic entry such as an agent', async () => {
    const tom = await joined('tom');
    server.setAwareness(NOTE, 900, {
      user: { id: 'maya', name: 'Docs agent', agent: { ref: 'AG-1' } },
    });
    await server.settle();
    expect(tom.awareness.getStates().get(900)).toMatchObject({ user: { agent: { ref: 'AG-1' } } });
  });
});

describe('collab test server: controls', () => {
  it('close() sends closed to every session of the note, or to one user', async () => {
    const maya = await joined('maya');
    const tom = await joined('tom');
    server.close(NOTE, 'trashed', 'maya');
    await server.settle();
    expect(maya.controls.at(-1)).toEqual({ t: 'closed', reason: 'trashed' });
    expect(tom.controls.at(-1)).not.toEqual({ t: 'closed', reason: 'trashed' });
    server.close(NOTE, 'removed');
    await server.settle();
    expect(tom.controls.at(-1)).toEqual({ t: 'closed', reason: 'removed' });
    expect(server.frameCount(NOTE, 'tom')).toBe(0);
  });

  it('dropSocket ends the connection abruptly with code 1006', async () => {
    const maya = await joined('maya');
    expect(server.socketCount('maya')).toBe(1);
    server.dropSocket('maya');
    await server.settle();
    expect(maya.closes).toEqual([1006]);
    expect(server.socketCount('maya')).toBe(0);
  });

  it('closeSocket closes with the given code', async () => {
    const maya = await joined('maya');
    server.closeSocket('maya', 4401);
    await server.settle();
    expect(maya.closes).toEqual([4401]);
  });

  it('refuseNextFrame turns the next SyncStep2 or Update into closed{resync} and applies nothing', async () => {
    const maya = await joined('maya');
    server.refuseNextFrame('maya');
    maya.type('x');
    maya.sendUpdate(Y.encodeStateAsUpdate(maya.doc));
    await server.settle();
    expect(maya.controls.at(-1)).toEqual({ t: 'closed', reason: 'resync' });
    expect(server.doc(NOTE).getText('t').toJSON()).toBe('');
    // the flag is used up
    maya.join();
    maya.step1();
    await server.settle();
    expect(server.doc(NOTE).getText('t').toJSON()).toBe('x');
  });

  it('sendControl delivers an arbitrary control message', async () => {
    const maya = await joined('maya');
    server.sendControl('maya', NOTE, { t: 'warning', reason: 'large' });
    await server.settle();
    expect(maya.controls.at(-1)).toEqual({ t: 'warning', reason: 'large' });
  });

  it('logs frames per session in received', async () => {
    await joined('maya');
    expect(server.received.map((f) => [f.userId, f.kind, f.sync ?? f.t])).toEqual([
      ['maya', 'control', 'join'],
      ['maya', 'sync', 'step1'],
      ['maya', 'sync', 'step2'],
    ]);
  });
});

describe('collab test server: accept (a server-side entry for foreign transports)', () => {
  /** A transport that records what the server sends, as an MSW `client` would. */
  function transport() {
    const sent: Uint8Array[] = [];
    const closed: number[] = [];
    return {
      sent,
      closed,
      send: (data: Uint8Array) => void sent.push(new Uint8Array(data)),
      close: (code: number) => void closed.push(code),
    };
  }
  const controlsOf = (sent: Uint8Array[]): ServerControl[] =>
    sent.flatMap((data) => {
      const frame = decodeFrame(data);
      return frame.kind === 'control' ? [decodeServerControl(frame.payload)] : [];
    });

  it('serves a join over the given transport: joined, then the server SyncStep1', () => {
    const t = transport();
    const session = server.accept('maya', t);
    session.message(encodeFrame('control', NOTE, encodeControl({ t: 'join' })));
    expect(controlsOf(t.sent)[0]).toEqual({
      t: 'joined',
      role: 'editor',
      read_only: false,
      doc_version: 0,
    });
    const kinds = t.sent.map((d) => decodeFrame(d).kind);
    expect(kinds).toEqual(['control', 'sync']);
    expect(server.socketCount('maya')).toBe(1);
  });

  it('accepts an ArrayBuffer as well as a Uint8Array', () => {
    const t = transport();
    const session = server.accept('maya', t);
    const frame = encodeFrame('control', NOTE, encodeControl({ t: 'join' }));
    session.message(
      frame.buffer.slice(frame.byteOffset, frame.byteOffset + frame.byteLength) as ArrayBuffer,
    );
    expect(controlsOf(t.sent)[0]).toMatchObject({ t: 'joined' });
  });

  it('applies a client update to the document and relays it to a session of the test socket', async () => {
    const t = transport();
    const session = server.accept('maya', t);
    session.message(encodeFrame('control', NOTE, encodeControl({ t: 'join' })));
    const tom = await joined('tom');
    const doc = new Y.Doc();
    doc.getText('t').insert(0, 'from maya');
    session.message(
      encodeFrame(
        'sync',
        NOTE,
        encodeSyncMessage({ type: 'update', data: Y.encodeStateAsUpdate(doc) }),
      ),
    );
    await server.settle();
    expect(tom.text()).toBe('from maya');
  });

  it('forgets the connection when the transport closes, and tolerates a repeat', () => {
    const t = transport();
    const session = server.accept('maya', t);
    session.message(encodeFrame('control', NOTE, encodeControl({ t: 'join' })));
    session.closed();
    session.closed();
    expect(server.socketCount('maya')).toBe(0);
  });

  it('closes the transport with the code when the server closes the socket', () => {
    const t = transport();
    server.accept('maya', t);
    server.closeSocket('maya', 4401);
    expect(t.closed).toEqual([4401]);
    expect(server.socketCount('maya')).toBe(0);
  });

  it('drops frames that arrive after the transport closed', () => {
    const t = transport();
    const session = server.accept('maya', t);
    session.closed();
    session.message(encodeFrame('control', NOTE, encodeControl({ t: 'join' })));
    expect(t.sent).toEqual([]);
  });
});

describe("collab test server: the Rust leader's rules (WK2b H1)", () => {
  const nilNote = '00000000-0000-0000-0000-000000000000';
  const rawControl = (client: ReturnType<typeof connect>, note: string, text: string): void => {
    client.ws.send(encodeFrame('control', note, new TextEncoder().encode(text)));
  };

  it('sends read_only{role} after joined, step1 and awareness to a viewer (socket.rs finish_join)', async () => {
    server.setRole(NOTE, 'viewer1', 'viewer');
    const viewer = await joined('viewer1', { answer: false });
    expect(viewer.controls).toEqual([
      { t: 'joined', role: 'viewer', read_only: true, doc_version: 0 },
      { t: 'read_only', reason: 'role' },
    ]);
  });

  it('says joined and read_only{role} when a role change makes a session read-only, and only joined on promotion', async () => {
    const maya = await joined('maya');
    server.setRole(NOTE, 'maya', 'viewer');
    await server.settle();
    expect(maya.controls.slice(-2)).toEqual([
      { t: 'joined', role: 'viewer', read_only: true, doc_version: 0 },
      { t: 'read_only', reason: 'role' },
    ]);
    server.setRole(NOTE, 'maya', 'editor');
    await server.settle();
    expect(maya.controls.at(-1)).toEqual({
      t: 'joined',
      role: 'editor',
      read_only: false,
      doc_version: 0,
    });
  });

  it('keeps the frame count across a re-evaluation joined (actor.rs: the count starts at the actor join only)', async () => {
    const maya = await joined('maya');
    maya.type('a');
    maya.sendUpdate(Y.encodeStateAsUpdate(maya.doc));
    await server.settle();
    expect(server.frameCount(NOTE, 'maya')).toBe(2);
    server.setRole(NOTE, 'maya', 'admin');
    await server.settle();
    expect(maya.controls.at(-1)).toMatchObject({ t: 'joined', role: 'admin' });
    expect(server.frameCount(NOTE, 'maya')).toBe(2);
    maya.type('b');
    maya.sendUpdate(Y.encodeStateAsUpdate(maya.doc));
    await server.settle();
    expect(server.frameCount(NOTE, 'maya')).toBe(3);
    await vi.advanceTimersByTimeAsync(100);
    expect(maya.controls.at(-1)).toEqual({ t: 'persisted', upto: 3 });
  });

  it('counts and acknowledges the frames of a read-only session at once, applying nothing', async () => {
    server.setRole(NOTE, 'viewer1', 'viewer');
    const viewer = await joined('viewer1', { answer: false });
    viewer.type('sneaky');
    viewer.sendUpdate(Y.encodeStateAsUpdate(viewer.doc));
    await server.settle();
    expect(server.doc(NOTE).getText('t').toJSON()).toBe('');
    expect(server.frameCount(NOTE, 'viewer1')).toBe(1);
    expect(viewer.controls.at(-1)).toEqual({ t: 'persisted', upto: 1 });
  });

  it('ignores a second join of a joined note: no new joined, the count goes on', async () => {
    const maya = await joined('maya');
    expect(server.frameCount(NOTE, 'maya')).toBe(1);
    maya.join();
    await server.settle();
    expect(maya.controls.filter((c) => c.t === 'joined')).toHaveLength(1);
    expect(server.frameCount(NOTE, 'maya')).toBe(1);
  });

  it('answers a sync frame of a note that is not joined with error{not_joined}', async () => {
    const client = connect(server, 'maya');
    await server.settle();
    client.step1();
    client.sendUpdate(Y.encodeStateAsUpdate(client.doc));
    await server.settle();
    expect(client.controls).toEqual([
      { t: 'error', code: 'not_joined' },
      { t: 'error', code: 'not_joined' },
    ]);
  });

  it('answers a malformed control message with error{bad_control}, a join of the nil note with error{bad_note} and ignores an unknown type', async () => {
    const client = connect(server, 'maya');
    await server.settle();
    rawControl(client, NOTE, '[]');
    rawControl(client, nilNote, '{"t":"join"}');
    rawControl(client, NOTE, '{"t":"whatever"}');
    await server.settle();
    expect(client.controls).toEqual([
      { t: 'error', code: 'bad_control' },
      { t: 'error', code: 'bad_note' },
    ]);
  });

  it('closes the socket with 1003 on a frame it cannot parse', async () => {
    const client = connect(server, 'maya');
    await server.settle();
    client.ws.send(new Uint8Array([9, 1, 2]));
    await server.settle();
    expect(client.closes).toEqual([1003]);
  });

  it('ends the note session with closed{resync} for an Update over 2 MB and keeps the document', async () => {
    const maya = await joined('maya');
    maya.sendUpdate(new Uint8Array(2 * 1024 * 1024 + 1));
    await server.settle();
    expect(maya.controls.at(-1)).toEqual({ t: 'closed', reason: 'resync' });
    expect(server.doc(NOTE).getText('t').toJSON()).toBe('');
  });

  it('drops an awareness frame over 8 KB', async () => {
    const maya = await joined('maya');
    const tom = await joined('tom');
    const doc = new Y.Doc();
    doc.clientID = 21;
    const awareness = new Awareness(doc);
    awareness.setLocalState({ user: { id: 'maya', name: 'x'.repeat(9000) } });
    maya.sendAwareness(encodeAwarenessUpdate(awareness, [21]));
    awareness.destroy();
    await server.settle();
    expect(tom.awareness.getStates().has(21)).toBe(false);
  });
});
