import type { MessagePortLike } from './protocol.ts';
import type { PanelMessageEvent, PanelWindowLike } from './panel.ts';

type Listener = (event: { data: unknown }) => void;

/** An in-memory port for tests. Messages reach the peer asynchronously, like a real port. */
export class FakePort implements MessagePortLike {
  peer: FakePort | null = null;
  closed = false;
  /** When true, the next `postMessage` throws, like a value that cannot be cloned. */
  failNextPost = false;
  /** Every message this port posted. */
  readonly sent: unknown[] = [];
  private readonly listeners = new Set<Listener>();

  postMessage(message: unknown): void {
    if (this.failNextPost) {
      this.failNextPost = false;
      throw new Error('DataCloneError');
    }
    this.sent.push(message);
    const peer = this.peer;
    if (this.closed || peer === null) {
      return;
    }
    queueMicrotask(() => {
      peer.deliver(message);
    });
  }

  close(): void {
    this.closed = true;
  }

  addEventListener(_type: 'message', listener: Listener): void {
    this.listeners.add(listener);
  }

  removeEventListener(_type: 'message', listener: Listener): void {
    this.listeners.delete(listener);
  }

  start(): void {}

  /** Number of registered message listeners. */
  get listenerCount(): number {
    return this.listeners.size;
  }

  deliver(message: unknown): void {
    if (this.closed) {
      return;
    }
    for (const listener of [...this.listeners]) {
      listener({ data: message });
    }
  }
}

/** Two connected fake ports. */
export function createFakePortPair(): [FakePort, FakePort] {
  const a = new FakePort();
  const b = new FakePort();
  a.peer = b;
  b.peer = a;
  return [a, b];
}

/** Lets pending microtasks and zero-delay timers run. */
export function flush(): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, 0);
  });
}

/** A fake window for `connect`. */
export class FakeWindow implements PanelWindowLike {
  readonly parent: object = {};
  private readonly listeners = new Set<(event: PanelMessageEvent) => void>();

  addEventListener(_type: 'message', listener: (event: PanelMessageEvent) => void): void {
    this.listeners.add(listener);
  }

  removeEventListener(_type: 'message', listener: (event: PanelMessageEvent) => void): void {
    this.listeners.delete(listener);
  }

  get listenerCount(): number {
    return this.listeners.size;
  }

  /** Delivers a message event to every listener. */
  dispatch(event: PanelMessageEvent): void {
    for (const listener of [...this.listeners]) {
      listener(event);
    }
  }
}
