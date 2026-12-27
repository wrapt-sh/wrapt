/** Browser wire types mirrored from wrapt-console-api/src/frames.rs (ADR-0053). */
export const CONSOLE_SUBPROTOCOL = 'harness.console.v1';

export type Mode = 'interactive' | 'read-only';
export type ErrorCode =
  'session_ended' | 'thread_suspended' | 'forbidden' | 'gateway_restart' | 'unavailable';
/** Browser to gateway. `window_open` and `window_close` are the owner's tabs (OS5c-3 D3). */
export type ClientFrame =
  | { t: 'resize'; cols: number; rows: number }
  | { t: 'ping' }
  | { t: 'window'; name: string }
  | { t: 'window_open' }
  | { t: 'window_close'; name: string };
export interface Viewer {
  user: string;
  mode: Mode;
}
/** The setup tab's state: absent when no setup runs or failed (OS5c-3 D3). */
export type SetupState = 'running' | 'failed';
export type GatewayFrame =
  | { t: 'mode'; readOnly: boolean }
  | { t: 'exit'; code: number }
  | { t: 'error'; code: ErrorCode }
  | { t: 'pong' }
  | {
      t: 'status';
      driver: string;
      viewers: Viewer[];
      windows: string[];
      sizedBy?: string;
      /** The machine opens and closes tabs (`window_open`, `window_close`); absent on an older one. */
      tabs?: boolean;
      setup?: SetupState;
    }
  /** The window this connection now shows: after its own select, open, or a close. */
  | { t: 'selected'; window: string }
  | { t: 'catching_up' };
export type StatusFrame = Extract<GatewayFrame, { t: 'status' }>;

/** D5's single-use ticket response. Tickets must never be logged or retained after connecting. */
export interface ConsoleTicket {
  url: string;
  ticket: string;
  expires_in: number;
  mode: Mode;
}
export type GetTicket = (threadKey: string) => Promise<ConsoleTicket>;

const ERROR_CODES: readonly string[] = [
  'session_ended',
  'thread_suspended',
  'forbidden',
  'gateway_restart',
  'unavailable',
];
const SETUP_STATES: readonly string[] = ['running', 'failed'];

/** A tmux window name as the gateway accepts it: 1 to 64 characters, no control characters, `:` or `.`. */
export function isWindowName(name: string): boolean {
  const characters = Array.from(name);
  return (
    characters.length > 0 &&
    characters.length <= 64 &&
    !characters.some((character) => {
      const code = character.codePointAt(0) ?? 0;
      return code < 32 || (code >= 127 && code <= 159) || character === ':' || character === '.';
    })
  );
}
function record(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}
function viewer(value: unknown): value is Viewer {
  return (
    record(value) &&
    typeof value['user'] === 'string' &&
    (value['mode'] === 'interactive' || value['mode'] === 'read-only')
  );
}

/** Drops malformed or unknown control frames without interpreting them as terminal output. */
export function parseGatewayFrame(text: string): GatewayFrame | undefined {
  let frame: unknown;
  try {
    frame = JSON.parse(text);
  } catch {
    return undefined;
  }
  if (!record(frame)) return undefined;
  switch (frame['t']) {
    case 'mode':
      return typeof frame['readOnly'] === 'boolean'
        ? { t: 'mode', readOnly: frame['readOnly'] }
        : undefined;
    case 'exit':
      return typeof frame['code'] === 'number' &&
        Number.isInteger(frame['code']) &&
        frame['code'] >= -2147483648 &&
        frame['code'] <= 2147483647
        ? { t: 'exit', code: frame['code'] }
        : undefined;
    case 'error':
      return typeof frame['code'] === 'string' && ERROR_CODES.includes(frame['code'])
        ? { t: 'error', code: frame['code'] as ErrorCode }
        : undefined;
    case 'pong':
      return { t: 'pong' };
    case 'catching_up':
      return { t: 'catching_up' };
    case 'status': {
      const { driver, viewers, windows, sizedBy, tabs, setup } = frame;
      if (
        typeof driver !== 'string' ||
        !Array.isArray(viewers) ||
        !viewers.every(viewer) ||
        !Array.isArray(windows) ||
        !windows.every((name: unknown) => typeof name === 'string') ||
        (sizedBy !== undefined && typeof sizedBy !== 'string') ||
        (tabs !== undefined && typeof tabs !== 'boolean') ||
        (setup !== undefined && (typeof setup !== 'string' || !SETUP_STATES.includes(setup)))
      )
        return undefined;
      return {
        t: 'status',
        driver,
        viewers,
        windows,
        ...(sizedBy === undefined ? {} : { sizedBy }),
        ...(tabs === undefined ? {} : { tabs }),
        ...(setup === undefined ? {} : { setup: setup as SetupState }),
      };
    }
    case 'selected': {
      const name = frame['window'];
      return typeof name === 'string' && isWindowName(name)
        ? { t: 'selected', window: name }
        : undefined;
    }
    default:
      return undefined;
  }
}
