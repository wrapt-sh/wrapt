import { clampZoom, zoomToRect, type Size, type Viewport } from '@wrapt/board-engine';
import type { PeerViewport, PresencePeer } from './presence';

/*
 * Follow a person (BRD-FR-25, plan BD7b decision 3): the viewport mirrors another person's view.
 * The state lives here, not in the document: it ends on the follower's own pan or zoom, on Esc or
 * Stop, or when the person leaves. The controller is plain logic over injected accessors; the
 * hooks that wire it to the store, the keys and the canvas are in `follow-hooks.ts`.
 */

/**
 * The viewport that shows what `peer` sees on a canvas of `own` size: the world rectangle
 * `(-x/zoom, -y/zoom, w/zoom, h/zoom)` fitted into the canvas, centred, zoom within 2%..800%. A
 * peer that sent no size is followed at its zoom (clamped) with the same world centre, assuming a
 * canvas of the follower's own size.
 */
export function followViewport(peer: PeerViewport, own: Size): Viewport {
  if (peer.w !== undefined && peer.h !== undefined) {
    const world = {
      x: -peer.x / peer.zoom,
      y: -peer.y / peer.zoom,
      w: peer.w / peer.zoom,
      h: peer.h / peer.zoom,
    };
    return zoomToRect(own, world, 0);
  }
  const zoom = clampZoom(peer.zoom);
  const centreX = (own.width / 2 - peer.x) / peer.zoom;
  const centreY = (own.height / 2 - peer.y) / peer.zoom;
  return { x: own.width / 2 - centreX * zoom, y: own.height / 2 - centreY * zoom, zoom };
}

export interface FollowDeps {
  /** The local person's id: never followed. */
  selfUserId: string | null;
  getViewport: () => Viewport;
  setViewport: (viewport: Viewport) => void;
  getSize: () => Size;
}

type Listener = () => void;

export class FollowController {
  private target: string | null = null;
  private appliedKey = '';
  private applying = false;
  private readonly listeners = new Set<Listener>();

  constructor(private readonly deps: FollowDeps) {}

  /** The user id of the person being followed, or null. */
  following = (): string | null => this.target;

  subscribe = (listener: Listener): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };

  private emit(): void {
    for (const listener of Array.from(this.listeners)) listener();
  }

  /** Starts following `userId` (not yourself, not an agent, not someone who is not here). */
  start(userId: string, peers: readonly PresencePeer[]): void {
    if (userId === this.deps.selfUserId) return;
    const mine = peers.filter((peer) => peer.userId === userId);
    if (mine.length === 0 || mine.every((peer) => peer.agent)) return;
    const changed = this.target !== userId;
    this.target = userId;
    this.appliedKey = '';
    if (changed) this.emit();
    this.update(peers);
  }

  /** Follows a person, or stops when that person is already followed (the avatar button). */
  toggle(userId: string, peers: readonly PresencePeer[]): void {
    if (this.target === userId) this.stop();
    else this.start(userId, peers);
  }

  /** The people changed: applies the followed person's new view, or stops if they left. */
  update(peers: readonly PresencePeer[]): void {
    if (this.target === null) return;
    const mine = peers.filter((peer) => peer.userId === this.target);
    if (mine.length === 0) {
      this.stop();
      return;
    }
    const view = mine.find((peer) => peer.viewport !== null)?.viewport ?? null;
    if (view === null) return; // nothing to mirror yet; applied when it arrives
    const key = JSON.stringify(view);
    if (key === this.appliedKey) return;
    this.appliedKey = key;
    this.applying = true;
    try {
      this.deps.setViewport(followViewport(view, this.deps.getSize()));
    } finally {
      this.applying = false;
    }
  }

  /** The store's viewport changed: if the controller did not do it, it was an own pan or zoom. */
  viewportChanged(): void {
    if (!this.applying) this.stop();
  }

  /** An own gesture on the canvas (wheel, pointer down). */
  gesture(): void {
    this.stop();
  }

  stop(): void {
    if (this.target === null) return;
    this.target = null;
    this.appliedKey = '';
    this.emit();
  }
}
