import {
  HELLO_TYPE,
  PROTOCOL_VERSION,
  isErrorCode,
  isMessagePortLike,
  isRecord,
  isTheme,
  type ErrorCode,
  type MessagePortLike,
  type Project,
  type RequestEnvelope,
  type RequestType,
  type Theme,
} from './protocol.ts';

/** The default time a request, or the wait for the host's hello, may take. */
export const DEFAULT_TIMEOUT_MS = 10_000;

/** The error every failed panel request rejects with. */
export class PanelError extends Error {
  readonly code: ErrorCode;

  constructor(code: ErrorCode, message: string) {
    super(message);
    this.name = 'PanelError';
    this.code = code;
  }
}

/** The message event the panel reads: the hello carries its port in `ports`. */
export interface PanelMessageEvent {
  data: unknown;
  source: unknown;
  ports: readonly unknown[];
}

/** The part of `window` that `connect` uses. Tests pass a fake. */
export interface PanelWindowLike {
  parent: unknown;
  addEventListener(type: 'message', listener: (event: PanelMessageEvent) => void): void;
  removeEventListener(type: 'message', listener: (event: PanelMessageEvent) => void): void;
}

/** Options of {@link connect}. */
export interface ConnectOptions {
  /** The window to listen on. Default: the global `window`. */
  target?: PanelWindowLike;
  /** How long to wait for the host's hello, and the default request timeout. Default: 10 s. */
  timeoutMs?: number;
}

/** Options of a data write or delete that must not overwrite a newer version. */
export interface DataWriteOptions {
  /** The version the caller last read; the host answers `conflict` when it changed. */
  ifMatch?: string;
}

/** Options of `data.list`. */
export interface DataListOptions {
  /** The cursor of the previous page. */
  cursor?: string;
  /** The page size; the host clamps it. */
  limit?: number;
}

/** The panel's storage. Everything goes through the host; a panel has no network access of its own. */
export interface PanelData {
  /** Reads one document of a collection. Rejects with `not_found` when it does not exist. */
  get(collection: string, key: string): Promise<unknown>;
  /** Creates or replaces one document. Rejects with `conflict` when `ifMatch` is stale. */
  put(collection: string, key: string, doc: unknown, options?: DataWriteOptions): Promise<unknown>;
  /** Deletes one document. Rejects with `conflict` when `ifMatch` is stale. */
  delete(collection: string, key: string, options?: DataWriteOptions): Promise<unknown>;
  /** Lists one page of a collection. */
  list(collection: string, options?: DataListOptions): Promise<unknown>;
}

/** A connection to the host, created by {@link connect}. */
export interface PanelClient {
  /** The host's current theme. */
  theme(): Promise<Theme>;
  /** The project the panel is shown for, or `null`. */
  project(): Promise<Project>;
  /** Asks the host to size the frame to `height` CSS pixels; the host clamps it. */
  resize(height: number): Promise<void>;
  /** Asks the host to navigate to a Wrapt path such as `/tasks/T-1`. */
  navigate(path: string): Promise<void>;
  /** The panel's storage. */
  data: PanelData;
  /** Calls `callback` on every theme change the host pushes. Returns the unsubscribe function. */
  onTheme(callback: (theme: Theme) => void): () => void;
  /** Closes the port. Pending requests reject with `unavailable`. */
  close(): void;
}

interface Pending {
  resolve: (value: unknown) => void;
  reject: (reason: PanelError) => void;
  timer: ReturnType<typeof setTimeout>;
}

const connections = new WeakMap<object, Promise<PanelClient>>();

function parseProject(value: unknown): Project {
  if (
    isRecord(value) &&
    typeof value['id'] === 'string' &&
    typeof value['slug'] === 'string' &&
    typeof value['name'] === 'string'
  ) {
    return { id: value['id'], slug: value['slug'], name: value['name'] };
  }
  return null;
}

function createClient(port: MessagePortLike, nonce: string, timeoutMs: number): PanelClient {
  const pending = new Map<string, Pending>();
  const themeListeners = new Set<(theme: Theme) => void>();
  let closed = false;
  let sequence = 0;

  const onMessage = (event: { data: unknown }): void => {
    const message = event.data;
    if (!isRecord(message) || message['v'] !== PROTOCOL_VERSION || message['nonce'] !== nonce) {
      return;
    }
    if (message['type'] === 'event') {
      if (message['name'] === 'theme' && isTheme(message['payload'])) {
        const theme = message['payload'];
        for (const listener of [...themeListeners]) {
          listener(theme);
        }
      }
      return;
    }
    if (message['type'] !== 'response' || typeof message['id'] !== 'string') {
      return;
    }
    const entry = pending.get(message['id']);
    if (entry === undefined) {
      return;
    }
    pending.delete(message['id']);
    clearTimeout(entry.timer);
    if (message['ok'] === true) {
      entry.resolve(message['payload']);
      return;
    }
    const error = message['error'];
    if (isRecord(error) && isErrorCode(error['code']) && typeof error['message'] === 'string') {
      entry.reject(new PanelError(error['code'], error['message']));
    } else {
      entry.reject(new PanelError('bad_message', 'The host sent a malformed error.'));
    }
  };

  port.addEventListener('message', onMessage);
  port.start?.();

  // The acknowledgement: tells the host the panel is alive before it asks for anything. Fire and
  // forget: no pending entry and no timer, so an answer (or none) never rejects `connect`.
  const ready: RequestEnvelope = { v: PROTOCOL_VERSION, id: 'ready', type: 'ready', nonce };
  try {
    port.postMessage(ready);
  } catch {
    // The host learns from the first real request instead.
  }

  const request = (type: RequestType, payload?: unknown): Promise<unknown> => {
    if (closed) {
      return Promise.reject(new PanelError('unavailable', 'The panel connection is closed.'));
    }
    sequence += 1;
    const id = `r${String(sequence)}`;
    return new Promise<unknown>((resolve, reject: (reason: PanelError) => void) => {
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new PanelError('timeout', `The host did not answer ${type} in time.`));
      }, timeoutMs);
      pending.set(id, { resolve, reject, timer });
      const envelope: RequestEnvelope = {
        v: PROTOCOL_VERSION,
        id,
        type,
        nonce,
        ...(payload === undefined ? {} : { payload }),
      };
      try {
        port.postMessage(envelope);
      } catch {
        pending.delete(id);
        clearTimeout(timer);
        reject(new PanelError('unavailable', 'The message could not be sent.'));
      }
    });
  };

  const data: PanelData = {
    get: (collection, key) => request('data.get', { collection, key }),
    put: (collection, key, doc, options) =>
      request('data.put', {
        collection,
        key,
        doc,
        ...(options?.ifMatch === undefined ? {} : { ifMatch: options.ifMatch }),
      }),
    delete: (collection, key, options) =>
      request('data.delete', {
        collection,
        key,
        ...(options?.ifMatch === undefined ? {} : { ifMatch: options.ifMatch }),
      }),
    list: (collection, options) =>
      request('data.list', {
        collection,
        ...(options?.cursor === undefined ? {} : { cursor: options.cursor }),
        ...(options?.limit === undefined ? {} : { limit: options.limit }),
      }),
  };

  return {
    theme: async () => {
      const value = await request('theme.get');
      return isTheme(value) ? value : 'light';
    },
    project: async () => parseProject(await request('project.get')),
    resize: async (height) => {
      await request('resize', { height });
    },
    navigate: async (path) => {
      await request('navigate', { path });
    },
    data,
    onTheme: (callback) => {
      themeListeners.add(callback);
      return () => {
        themeListeners.delete(callback);
      };
    },
    close: () => {
      if (closed) {
        return;
      }
      closed = true;
      port.removeEventListener('message', onMessage);
      port.close();
      themeListeners.clear();
      for (const entry of pending.values()) {
        clearTimeout(entry.timer);
        entry.reject(new PanelError('unavailable', 'The panel connection was closed.'));
      }
      pending.clear();
    },
  };
}

/**
 * Waits for the host's `wrapt.hello` and returns a client on the transferred port.
 *
 * Only a message whose source is the parent window counts, and only the first valid hello of a
 * page load is used; later ones are ignored. Calling `connect` again on the same window returns
 * the same promise. Rejects with a `timeout` {@link PanelError} when no hello arrives in time.
 *
 * @param options The window to listen on and the timeout.
 */
export function connect(options: ConnectOptions = {}): Promise<PanelClient> {
  const target: PanelWindowLike = options.target ?? window;
  const existing = connections.get(target);
  if (existing !== undefined) {
    return existing;
  }
  const timeoutMs = options.timeoutMs ?? DEFAULT_TIMEOUT_MS;
  const promise = new Promise<PanelClient>((resolve, reject: (reason: PanelError) => void) => {
    const listener = (event: PanelMessageEvent): void => {
      if (event.source !== target.parent) {
        return;
      }
      const data = event.data;
      if (
        !isRecord(data) ||
        data['type'] !== HELLO_TYPE ||
        data['v'] !== PROTOCOL_VERSION ||
        typeof data['nonce'] !== 'string' ||
        data['nonce'] === ''
      ) {
        return;
      }
      const port: unknown = event.ports[0];
      if (!isMessagePortLike(port)) {
        return;
      }
      clearTimeout(timer);
      target.removeEventListener('message', listener);
      resolve(createClient(port, data['nonce'], timeoutMs));
    };
    const timer = setTimeout(() => {
      target.removeEventListener('message', listener);
      connections.delete(target);
      reject(new PanelError('timeout', 'The host did not say hello in time.'));
    }, timeoutMs);
    target.addEventListener('message', listener);
  });
  connections.set(target, promise);
  return promise;
}
