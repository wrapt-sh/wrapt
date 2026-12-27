import { readFileSync } from 'node:fs';
import * as decoding from 'lib0/decoding';
import * as encoding from 'lib0/encoding';
import { describe, expect, it } from 'vitest';
import * as syncProtocol from 'y-protocols/sync';
import * as Y from 'yjs';
import {
  bytesToNoteId,
  decodeClientControl,
  decodeFrame,
  decodeServerControl,
  decodeSyncMessage,
  encodeControl,
  encodeFrame,
  encodeSyncMessage,
  FrameError,
  noteIdToBytes,
  ROLES,
} from './frames.ts';

const NOTE = '0198f0a0-1b2c-7d3e-8f40-516273849a0b';

describe('frames', () => {
  it('round-trips each kind with the 16 bytes of the note UUID', () => {
    for (const kind of ['sync', 'awareness', 'control'] as const) {
      const payload = Uint8Array.of(1, 2, 3, 255);
      const bytes = encodeFrame(kind, NOTE, payload);
      expect(bytes.length).toBe(17 + payload.length);
      expect(bytes[0]).toBe({ sync: 0, awareness: 1, control: 2 }[kind]);
      expect([...bytes.subarray(1, 17)]).toEqual([...noteIdToBytes(NOTE)]);
      const frame = decodeFrame(bytes);
      expect(frame.kind).toBe(kind);
      expect(frame.noteId).toBe(NOTE);
      expect([...frame.payload]).toEqual([...payload]);
    }
  });

  it('writes the UUID in RFC 4122 byte order', () => {
    expect([...noteIdToBytes(NOTE)].map((b) => b.toString(16).padStart(2, '0')).join('')).toBe(
      NOTE.replaceAll('-', ''),
    );
    expect(bytesToNoteId(noteIdToBytes(NOTE))).toBe(NOTE);
  });

  it('rejects a bad note id, a short frame and an unknown kind', () => {
    expect(() => noteIdToBytes('N-1')).toThrow(FrameError);
    expect(() => encodeFrame('sync', 'not-a-uuid', new Uint8Array())).toThrow(FrameError);
    expect(() => decodeFrame(new Uint8Array(16))).toThrow(FrameError);
    const unknown = encodeFrame('sync', NOTE, new Uint8Array());
    unknown[0] = 3;
    expect(() => decodeFrame(unknown)).toThrow(FrameError);
  });

  it('accepts an empty payload', () => {
    expect(decodeFrame(encodeFrame('control', NOTE, new Uint8Array())).payload.length).toBe(0);
  });
});

describe('sync payloads', () => {
  it('are y-protocols sync messages without a leading message type', () => {
    const doc = new Y.Doc();
    doc.getText('t').insert(0, 'hello');
    const target = new Y.Doc();

    const step1 = encoding.createEncoder();
    syncProtocol.writeSyncStep1(step1, doc);
    const own = encodeSyncMessage({ type: 'step1', data: Y.encodeStateVector(doc) });
    expect([...own]).toEqual([...encoding.toUint8Array(step1)]);

    const step2 = encodeSyncMessage({ type: 'step2', data: Y.encodeStateAsUpdate(doc) });
    const reply = encoding.createEncoder();
    syncProtocol.readSyncMessage(decoding.createDecoder(step2), reply, target, 'test');
    expect(target.getText('t').toJSON()).toBe('hello');

    doc.getText('t').insert(5, '!');
    const update = encodeSyncMessage({ type: 'update', data: Y.encodeStateAsUpdate(doc) });
    syncProtocol.readSyncMessage(decoding.createDecoder(update), reply, target, 'test');
    expect(target.getText('t').toJSON()).toBe('hello!');
  });

  it('decode what y-protocols writes', () => {
    const doc = new Y.Doc();
    doc.getText('t').insert(0, 'x');
    const enc = encoding.createEncoder();
    syncProtocol.writeUpdate(enc, Y.encodeStateAsUpdate(doc));
    const message = decodeSyncMessage(encoding.toUint8Array(enc));
    expect(message.type).toBe('update');
    expect([...message.data]).toEqual([...Y.encodeStateAsUpdate(doc)]);

    const enc2 = encoding.createEncoder();
    syncProtocol.writeSyncStep2(enc2, doc);
    expect(decodeSyncMessage(encoding.toUint8Array(enc2)).type).toBe('step2');
    const enc1 = encoding.createEncoder();
    syncProtocol.writeSyncStep1(enc1, doc);
    expect(decodeSyncMessage(encoding.toUint8Array(enc1)).type).toBe('step1');
  });

  it('reject an unknown sync type and truncated data', () => {
    expect(() => decodeSyncMessage(Uint8Array.of(9, 0))).toThrow(FrameError);
    expect(() => decodeSyncMessage(Uint8Array.of(1, 5, 1))).toThrow(FrameError);
    expect(() => decodeSyncMessage(new Uint8Array())).toThrow(FrameError);
  });
});

describe('control payloads', () => {
  it('encode the client messages as UTF-8 JSON with a t field', () => {
    expect(new TextDecoder().decode(encodeControl({ t: 'join' }))).toBe('{"t":"join"}');
    expect(decodeClientControl(encodeControl({ t: 'leave' }))).toEqual({ t: 'leave' });
  });

  it('decode every server message', () => {
    const cases = [
      { t: 'joined', role: 'editor', read_only: false, doc_version: 3 },
      // a board's owner (Boards roles: viewer, commenter, editor, owner)
      { t: 'joined', role: 'owner', read_only: false, doc_version: 1 },
      { t: 'persisted', upto: 4 },
      { t: 'read_only', reason: 'too_large' },
      { t: 'warning', reason: 'large' },
      { t: 'closed', reason: 'resync' },
      { t: 'error', code: 'rate_limited' },
    ] as const;
    for (const message of cases) {
      expect(decodeServerControl(new TextEncoder().encode(JSON.stringify(message)))).toEqual(
        message,
      );
    }
  });

  it('reject JSON that does not parse, has no known t, or has wrong fields', () => {
    const bytes = (text: string): Uint8Array => new TextEncoder().encode(text);
    expect(() => decodeServerControl(bytes('{nope'))).toThrow(FrameError);
    expect(() => decodeServerControl(bytes('[]'))).toThrow(FrameError);
    expect(() => decodeServerControl(bytes('{"t":"mystery"}'))).toThrow(FrameError);
    expect(() => decodeServerControl(bytes('{"t":"persisted","upto":"x"}'))).toThrow(FrameError);
    expect(() => decodeServerControl(bytes('{"t":"closed","reason":"boom"}'))).toThrow(FrameError);
    expect(() => decodeServerControl(bytes('{"t":"joined","role":"god"}'))).toThrow(FrameError);
    expect(() => decodeClientControl(bytes('{"t":"hi"}'))).toThrow(FrameError);
  });
});

describe('the roles the server can send', () => {
  // `wire-roles.json` is read by the Rust tests too (notes `SpaceRole`, boards `BoardRole`), so a
  // role added on either side without the other fails a suite.
  it('are exactly the roles of the notes and boards authorities', () => {
    const fixture = JSON.parse(
      readFileSync(new URL('./wire-roles.json', import.meta.url), 'utf8'),
    ) as { notes: string[]; boards: string[] };
    const wire = [...new Set([...fixture.notes, ...fixture.boards])].sort();
    expect([...ROLES].sort()).toEqual(wire);
    for (const role of wire) {
      const bytes = new TextEncoder().encode(
        JSON.stringify({ t: 'joined', role, read_only: false, doc_version: 1 }),
      );
      expect(decodeServerControl(bytes)).toMatchObject({ t: 'joined', role });
    }
  });
});
