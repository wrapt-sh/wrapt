/**
 * The wire protocol between a plugin panel (an iframe sandboxed with `allow-scripts` only) and the
 * Wrapt host page. This file is the single source of truth: the panel side (`./panel.ts`) and
 * the host side (`./host/router.ts`) both import every constant and type from here.
 *
 * The transport is a `MessageChannel`. The host sends one `wrapt.hello` message to the frame
 * with one port transferred; every later message travels over that port and carries the nonce from
 * the hello. No token, cookie or credential is ever part of a message.
 */

/** The protocol version carried in every message as `v`. */
export const PROTOCOL_VERSION = 1;

/** The largest accepted message, measured as UTF-8 bytes of its JSON serialization (64 KiB). */
export const MAX_MESSAGE_BYTES = 64 * 1024;

/** The `type` of the handshake message the host posts to the frame window. */
export const HELLO_TYPE = 'wrapt.hello';

/** The theme the host shows; panels follow it. */
export type Theme = 'light' | 'dark';

/** The project the panel is shown for, or `null` when the viewer is not inside a project. */
export type Project = { id: string; slug: string; name: string } | null;

/** The request types a panel may send. Anything else is answered with `unknown_type`. */
export const REQUEST_TYPES = [
  'ready',
  'theme.get',
  'project.get',
  'resize',
  'navigate',
  'data.get',
  'data.put',
  'data.delete',
  'data.list',
] as const;

/** One of {@link REQUEST_TYPES}. */
export type RequestType = (typeof REQUEST_TYPES)[number];

/** The error codes of a failed response. */
export const ERROR_CODES = [
  'bad_message',
  'too_large',
  'unknown_type',
  'forbidden_path',
  'not_found',
  'conflict',
  'unavailable',
  'timeout',
] as const;

/** One of {@link ERROR_CODES}. */
export type ErrorCode = (typeof ERROR_CODES)[number];

/**
 * The payload of each request type. `ready`, `theme.get` and `project.get` take none. `ready` is
 * sent once by `connect()` right after the hello, so the host knows the panel is alive.
 */
export interface RequestPayloads {
  ready: undefined;
  'theme.get': undefined;
  'project.get': undefined;
  resize: { height: number };
  navigate: { path: string };
  'data.get': { collection: string; key: string };
  'data.put': { collection: string; key: string; doc: unknown; ifMatch?: string };
  'data.delete': { collection: string; key: string; ifMatch?: string };
  'data.list': { collection: string; cursor?: string; limit?: number };
}

/** A request, panel to host. `payload` is absent for requests that take none. */
export interface RequestEnvelope {
  v: typeof PROTOCOL_VERSION;
  id: string;
  type: string;
  nonce: string;
  payload?: unknown;
}

/** The failure part of a response. */
export interface ErrorInfo {
  code: ErrorCode;
  message: string;
}

/** A response, host to panel, with the id of the request it answers. */
export interface ResponseEnvelope {
  v: typeof PROTOCOL_VERSION;
  id: string;
  type: 'response';
  nonce: string;
  ok: boolean;
  payload?: unknown;
  error?: ErrorInfo;
}

/** A push, host to panel. Only `theme` exists. */
export interface EventEnvelope {
  v: typeof PROTOCOL_VERSION;
  id: string;
  type: 'event';
  nonce: string;
  name: 'theme';
  payload: Theme;
}

/** The handshake message posted to the frame window, with one `MessagePort` transferred. */
export interface HelloMessage {
  type: typeof HELLO_TYPE;
  v: typeof PROTOCOL_VERSION;
  nonce: string;
}

/**
 * The part of a `MessagePort` this package uses. A real `MessagePort` satisfies it; tests inject
 * fakes. `start` is optional because only a real port needs it.
 */
export interface MessagePortLike {
  postMessage(message: unknown): void;
  close(): void;
  addEventListener(type: 'message', listener: (event: { data: unknown }) => void): void;
  removeEventListener(type: 'message', listener: (event: { data: unknown }) => void): void;
  start?(): void;
}

/** Whether `value` is one of the request types. */
export function isRequestType(value: unknown): value is RequestType {
  return typeof value === 'string' && (REQUEST_TYPES as readonly string[]).includes(value);
}

/** Whether `value` is one of the error codes. */
export function isErrorCode(value: unknown): value is ErrorCode {
  return typeof value === 'string' && (ERROR_CODES as readonly string[]).includes(value);
}

/** Whether `value` is a theme. */
export function isTheme(value: unknown): value is Theme {
  return value === 'light' || value === 'dark';
}

/** Whether `value` is a non-null object that is not an array. */
export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** Whether `value` has the methods of a port. */
export function isMessagePortLike(value: unknown): value is MessagePortLike {
  return (
    isRecord(value) &&
    typeof value['postMessage'] === 'function' &&
    typeof value['close'] === 'function' &&
    typeof value['addEventListener'] === 'function' &&
    typeof value['removeEventListener'] === 'function'
  );
}

/**
 * The size of `value` in UTF-8 bytes of its JSON serialization, or `null` when it cannot be
 * serialized (a cycle, a `BigInt`).
 */
export function serializedSize(value: unknown): number | null {
  try {
    const json = JSON.stringify(value);
    return new TextEncoder().encode(json).length;
  } catch {
    return null;
  }
}
