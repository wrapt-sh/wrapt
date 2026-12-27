import type { Point } from '@wrapt/board-engine';
import type { Awareness } from 'y-protocols/awareness';

/*
 * Presence on a board: who is here, where their pointer is and what they have selected. It rides
 * on the provider's awareness (never in the document): `user` is set by the session, this module
 * adds `cursor` (a world point, or null), `selection` (item ids) and `viewport` (what the person sees). The provider sends awareness
 * at most every 150 ms; the local cursor is throttled to 50 ms before that.
 */

/** The hue (0..359) of a person: the same as their avatar's (`--av-h` of `Avatar`, same hash). */
export function userHue(seed: string): number {
  let hash = 2166136261;
  for (let i = 0; i < seed.length; i += 1) {
    hash = Math.imul(hash ^ seed.charCodeAt(i), 16777619) >>> 0;
  }
  hash ^= hash >>> 16;
  hash = Math.imul(hash, 0x85ebca6b) >>> 0;
  hash ^= hash >>> 13;
  hash = Math.imul(hash, 0xc2b2ae35) >>> 0;
  hash ^= hash >>> 16;
  hash >>>= 0;
  return hash % 360;
}

export interface PresencePeer {
  clientId: number;
  userId: string;
  name: string;
  hue: number;
  /** Where the pointer is (world units); null when it is away or has been still for a while. */
  cursor: Point | null;
  selection: string[];
  /** What they see (ADR-0101 §5, `w` and `h` are their canvas size in px); null until sent. */
  viewport: PeerViewport | null;
  /** An agent's presence (never followed); people are not marked. */
  agent: boolean;
}

export interface PeerViewport {
  x: number;
  y: number;
  zoom: number;
  w?: number;
  h?: number;
}

export interface PresenceOptions {
  /** How long a still cursor stays visible, in ms (default 10 s). */
  cursorTtl?: number;
  now?: () => number;
}

const DEFAULT_TTL = 10_000;

function readCursor(value: unknown): Point | null {
  if (typeof value !== 'object' || value === null) return null;
  const { x, y } = value as Record<string, unknown>;
  return typeof x === 'number' && typeof y === 'number' && Number.isFinite(x) && Number.isFinite(y)
    ? { x, y }
    : null;
}

function finite(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

/** A viewport as awareness carries it; anything with a non-finite number or a zoom <= 0 is none. */
export function readViewport(value: unknown): PeerViewport | null {
  if (typeof value !== 'object' || value === null) return null;
  const { x, y, zoom, w, h } = value as Record<string, unknown>;
  if (!finite(x) || !finite(y) || !finite(zoom) || zoom <= 0) return null;
  if (finite(w) && finite(h) && w > 0 && h > 0) return { x, y, zoom, w, h };
  return { x, y, zoom };
}

function readSelection(value: unknown): string[] {
  return Array.isArray(value)
    ? (value as unknown[]).filter((entry): entry is string => typeof entry === 'string')
    : [];
}

type Listener = () => void;

/**
 * The people on the board other than the local one, read from awareness. `peers()` returns the
 * same array until something changes (a person arrives, leaves, moves or selects, or a cursor goes
 * idle), so it suits `useSyncExternalStore`.
 */
export class PresenceModel {
  private readonly listeners = new Set<Listener>();
  private readonly moved = new Map<number, { key: string; at: number }>();
  private readonly ttl: number;
  private readonly now: () => number;
  private snapshot: PresencePeer[] = [];
  private timer: ReturnType<typeof setTimeout> | undefined;
  private attached = false;

  constructor(
    private readonly awareness: Awareness,
    options: PresenceOptions = {},
  ) {
    this.ttl = options.cursorTtl ?? DEFAULT_TTL;
    this.now = options.now ?? Date.now;
    this.attach();
  }

  /** Starts reading awareness (the constructor does; call it again after `detach`). */
  attach(): void {
    if (this.attached) return;
    this.attached = true;
    this.awareness.on('change', this.onChange);
    this.refresh(this.listeners.size > 0);
  }

  /** Stops reading awareness and drops the idle timer; the listeners stay for `attach`. */
  detach(): void {
    if (!this.attached) return;
    this.attached = false;
    this.awareness.off('change', this.onChange);
    if (this.timer !== undefined) clearTimeout(this.timer);
    this.timer = undefined;
  }

  private readonly onChange = (): void => {
    this.refresh(true);
  };

  private refresh(notify: boolean): void {
    if (!this.attached) return;
    const at = this.now();
    const peers: PresencePeer[] = [];
    const seen = new Set<number>();
    for (const [clientId, state] of this.awareness.getStates()) {
      if (clientId === this.awareness.clientID) continue;
      const user: unknown = state['user'];
      if (typeof user !== 'object' || user === null) continue;
      const { id, name } = user as Record<string, unknown>;
      if (typeof id !== 'string') continue;
      seen.add(clientId);
      const cursor = readCursor(state['cursor']);
      const key = cursor === null ? '' : `${String(cursor.x)},${String(cursor.y)}`;
      const previous = this.moved.get(clientId);
      if (previous === undefined || previous.key !== key) this.moved.set(clientId, { key, at });
      const lastMove = this.moved.get(clientId)?.at ?? at;
      peers.push({
        clientId,
        userId: id,
        name: typeof name === 'string' && name !== '' ? name : 'Someone',
        hue: userHue(id),
        cursor: cursor !== null && at - lastMove < this.ttl ? cursor : null,
        selection: readSelection(state['selection']),
        viewport: readViewport(state['viewport']),
        agent: (user as Record<string, unknown>)['kind'] === 'agent',
      });
    }
    for (const clientId of Array.from(this.moved.keys())) {
      if (!seen.has(clientId)) this.moved.delete(clientId);
    }
    if (JSON.stringify(peers) !== JSON.stringify(this.snapshot)) this.snapshot = peers;
    this.schedule(at);
    if (notify) for (const listener of Array.from(this.listeners)) listener();
  }

  // One timer for the next moment a visible cursor goes idle.
  private schedule(at: number): void {
    if (this.timer !== undefined) clearTimeout(this.timer);
    this.timer = undefined;
    let next = Infinity;
    for (const peer of this.snapshot) {
      if (peer.cursor === null) continue;
      const moved = this.moved.get(peer.clientId);
      if (moved) next = Math.min(next, moved.at + this.ttl);
    }
    if (next === Infinity) return;
    this.timer = setTimeout(
      () => {
        this.timer = undefined;
        this.refresh(true);
      },
      Math.max(0, next - at) + 1,
    );
  }

  peers(): PresencePeer[] {
    return this.snapshot;
  }

  subscribe = (listener: Listener): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  dispose(): void {
    this.detach();
    this.listeners.clear();
  }
}

export interface PublisherOptions {
  /** The shortest time between two cursor sends, in ms (default 50). */
  intervalMs?: number;
  now?: () => number;
}

/** Publishes the local cursor (throttled) and selection to awareness. */
export class PresencePublisher {
  private readonly interval: number;
  private readonly now: () => number;
  private lastSent = -Infinity;
  private pending: { point: Point | null } | undefined;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private selected = '';
  private viewKey = '';
  private disposed = false;

  constructor(
    private readonly awareness: Awareness,
    options: PublisherOptions = {},
  ) {
    this.interval = options.intervalMs ?? 50;
    this.now = options.now ?? Date.now;
  }

  private flush(): void {
    const pending = this.pending;
    this.pending = undefined;
    if (!pending || this.disposed) return;
    this.lastSent = this.now();
    const point = pending.point;
    this.awareness.setLocalStateField(
      'cursor',
      point === null ? null : { x: Math.round(point.x), y: Math.round(point.y) },
    );
  }

  /** The pointer moved (a world point) or left the canvas (null). */
  cursor(point: Point | null): void {
    if (this.disposed) return;
    this.pending = { point };
    if (this.timer !== undefined) return;
    const wait = this.lastSent + this.interval - this.now();
    if (wait <= 0) {
      this.flush();
      return;
    }
    this.timer = setTimeout(() => {
      this.timer = undefined;
      this.flush();
    }, wait);
  }

  /** The selection changed; sent at once, and only when it differs from the last one sent. */
  selection(ids: readonly string[]): void {
    if (this.disposed) return;
    const key = ids.join(',');
    if (key === this.selected && this.awareness.getLocalState()?.['selection'] !== undefined)
      return;
    this.selected = key;
    this.awareness.setLocalStateField('selection', [...ids]);
  }

  /**
   * The local viewport and canvas size changed: written to awareness at once (the provider
   * throttles what goes on the wire to 150 ms), and only when it differs from the last one.
   */
  viewport(
    view: { x: number; y: number; zoom: number },
    size?: { width: number; height: number },
  ): void {
    if (this.disposed) return;
    const next: PeerViewport = {
      x: view.x,
      y: view.y,
      zoom: view.zoom,
      ...(size && size.width > 0 && size.height > 0
        ? { w: Math.round(size.width), h: Math.round(size.height) }
        : {}),
    };
    const key = JSON.stringify(next);
    if (key === this.viewKey && this.awareness.getLocalState()?.['viewport'] !== undefined) return;
    this.viewKey = key;
    this.awareness.setLocalStateField('viewport', next);
  }

  /** Clears the cursor and the selection and stops. */
  dispose(): void {
    if (this.disposed) return;
    if (this.timer !== undefined) clearTimeout(this.timer);
    this.timer = undefined;
    this.pending = undefined;
    this.disposed = true;
    this.awareness.setLocalStateField('cursor', null);
    this.awareness.setLocalStateField('selection', []);
    this.awareness.setLocalStateField('viewport', null);
  }
}
