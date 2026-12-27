import * as decoding from 'lib0/decoding';
import * as encoding from 'lib0/encoding';

/**
 * The collaboration socket's wire format (WK2a D8). Every frame is
 * `kind (1 byte) | note id (16 bytes, the UUID's bytes) | payload`. This module is the only place
 * that knows the encoding, for the client and for the test server alike.
 */

export type FrameKind = 'sync' | 'awareness' | 'control';

export type Frame = { kind: FrameKind; noteId: string; payload: Uint8Array };

/** A frame or payload that cannot be decoded. */
export class FrameError extends Error {
  override readonly name = 'FrameError';
}

const KIND_BYTES: Record<FrameKind, number> = { sync: 0, awareness: 1, control: 2 };
const KINDS: readonly FrameKind[] = ['sync', 'awareness', 'control'];
const HEADER_BYTES = 17;
const UUID_PATTERN = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

/** The 16 bytes of a UUID string, in RFC 4122 order. */
export function noteIdToBytes(noteId: string): Uint8Array {
  if (!UUID_PATTERN.test(noteId)) throw new FrameError(`not a UUID: ${noteId}`);
  const hex = noteId.replaceAll('-', '');
  const bytes = new Uint8Array(16);
  for (let i = 0; i < 16; i += 1) bytes[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  return bytes;
}

/** The lower-case UUID string of 16 bytes. */
export function bytesToNoteId(bytes: Uint8Array): string {
  if (bytes.length !== 16) throw new FrameError('a note id is 16 bytes');
  const hex = [...bytes].map((b) => b.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

export function encodeFrame(kind: FrameKind, noteId: string, payload: Uint8Array): Uint8Array {
  const frame = new Uint8Array(HEADER_BYTES + payload.length);
  frame[0] = KIND_BYTES[kind];
  frame.set(noteIdToBytes(noteId), 1);
  frame.set(payload, HEADER_BYTES);
  return frame;
}

export function decodeFrame(data: Uint8Array): Frame {
  if (data.length < HEADER_BYTES) throw new FrameError('frame shorter than 17 bytes');
  const kind = KINDS[data[0] ?? -1];
  if (kind === undefined) throw new FrameError(`unknown frame kind ${String(data[0])}`);
  return {
    kind,
    noteId: bytesToNoteId(data.subarray(1, HEADER_BYTES)),
    payload: data.subarray(HEADER_BYTES),
  };
}

// --- sync -----------------------------------------------------------------------------------

export type SyncType = 'step1' | 'step2' | 'update';

/** A y-protocols sync message: `step1` carries a state vector, the others a Yjs v1 update. */
export type SyncMessage = { type: SyncType; data: Uint8Array };

const SYNC_TYPES: readonly SyncType[] = ['step1', 'step2', 'update'];

/** What `y-protocols/sync` writes, without y-websocket's leading message type. */
export function encodeSyncMessage(message: SyncMessage): Uint8Array {
  const encoder = encoding.createEncoder();
  encoding.writeVarUint(encoder, SYNC_TYPES.indexOf(message.type));
  encoding.writeVarUint8Array(encoder, message.data);
  return encoding.toUint8Array(encoder);
}

export function decodeSyncMessage(payload: Uint8Array): SyncMessage {
  try {
    const decoder = decoding.createDecoder(payload);
    const type = SYNC_TYPES[decoding.readVarUint(decoder)];
    if (type === undefined) throw new FrameError('unknown sync message type');
    return { type, data: decoding.readVarUint8Array(decoder) };
  } catch (error) {
    throw error instanceof FrameError ? error : new FrameError('malformed sync message');
  }
}

// --- control --------------------------------------------------------------------------------

/**
 * Every role the server names in `joined`, for any document kind: Notes send viewer, commenter,
 * editor and admin; Boards send viewer, commenter, editor and owner (ADR-0101). The Rust enums are
 * pinned against `wire-roles.json`, which `frames.test.ts` compares with this list.
 */
export type Role = 'viewer' | 'commenter' | 'editor' | 'admin' | 'owner';
export type ReadOnlyReason = 'role' | 'too_large' | 'disabled';
export type ClosedReason = 'not_found' | 'removed' | 'trashed' | 'disabled' | 'capacity' | 'resync';

export type ClientControl = { t: 'join' } | { t: 'leave' };

export type ServerControl =
  | { t: 'joined'; role: Role; read_only: boolean; doc_version: number }
  | { t: 'persisted'; upto: number }
  | { t: 'read_only'; reason: ReadOnlyReason }
  | { t: 'warning'; reason: 'large' }
  | { t: 'closed'; reason: ClosedReason }
  | { t: 'error'; code: string };

export const ROLES: readonly string[] = ['viewer', 'commenter', 'editor', 'admin', 'owner'];
const READ_ONLY_REASONS: readonly string[] = ['role', 'too_large', 'disabled'];
const CLOSED_REASONS: readonly string[] = [
  'not_found',
  'removed',
  'trashed',
  'disabled',
  'capacity',
  'resync',
];

export function encodeControl(message: ClientControl | ServerControl): Uint8Array {
  return new TextEncoder().encode(JSON.stringify(message));
}

function parseControl(payload: Uint8Array): Record<string, unknown> {
  let value: unknown;
  try {
    value = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(payload));
  } catch {
    throw new FrameError('control payload is not JSON');
  }
  if (typeof value !== 'object' || value === null || Array.isArray(value)) {
    throw new FrameError('control payload is not an object');
  }
  return value as Record<string, unknown>;
}

export function decodeClientControl(payload: Uint8Array): ClientControl {
  const value = parseControl(payload);
  if (value['t'] === 'join') return { t: 'join' };
  if (value['t'] === 'leave') return { t: 'leave' };
  throw new FrameError('unknown client control message');
}

export function decodeServerControl(payload: Uint8Array): ServerControl {
  const value = parseControl(payload);
  const text = (key: string): string | undefined => {
    const field = value[key];
    return typeof field === 'string' ? field : undefined;
  };
  switch (value['t']) {
    case 'joined': {
      const role = text('role');
      const readOnly = value['read_only'];
      const version = value['doc_version'];
      if (role === undefined || !ROLES.includes(role) || typeof readOnly !== 'boolean') break;
      return {
        t: 'joined',
        role: role as Role,
        read_only: readOnly,
        doc_version: typeof version === 'number' ? version : 0,
      };
    }
    case 'persisted': {
      const upto = value['upto'];
      if (typeof upto !== 'number' || !Number.isInteger(upto) || upto < 0) break;
      return { t: 'persisted', upto };
    }
    case 'read_only': {
      const reason = text('reason');
      if (reason === undefined || !READ_ONLY_REASONS.includes(reason)) break;
      return { t: 'read_only', reason: reason as ReadOnlyReason };
    }
    case 'warning': {
      if (text('reason') !== 'large') break;
      return { t: 'warning', reason: 'large' };
    }
    case 'closed': {
      const reason = text('reason');
      if (reason === undefined || !CLOSED_REASONS.includes(reason)) break;
      return { t: 'closed', reason: reason as ClosedReason };
    }
    case 'error':
      return { t: 'error', code: text('code') ?? 'unknown' };
    default:
      break;
  }
  throw new FrameError('unknown or malformed server control message');
}
