import { describe, expect, it, vi } from 'vitest';
import { FollowController, followViewport, type FollowDeps } from './follow';
import type { PeerViewport, PresencePeer } from './presence';

const ME = 'user-me';

function peer(userId: string, viewport: PeerViewport | null, extra: Partial<PresencePeer> = {}) {
  return {
    clientId: userId.length,
    userId,
    name: `Name ${userId}`,
    hue: 10,
    cursor: null,
    selection: [],
    viewport,
    agent: false,
    ...extra,
  } satisfies PresencePeer;
}

function setup(size = { width: 1000, height: 600 }) {
  let viewport = { x: 0, y: 0, zoom: 1 };
  const deps: FollowDeps = {
    selfUserId: ME,
    getViewport: () => viewport,
    setViewport: (next) => {
      viewport = next;
    },
    getSize: () => size,
  };
  const follow = new FollowController(deps);
  return { follow, view: () => viewport, set: (v: typeof viewport) => (viewport = v) };
}

describe('followViewport (fit maths)', () => {
  const size = { width: 1000, height: 600 };

  it('shows the same world rectangle at the same canvas size', () => {
    expect(followViewport({ x: -200, y: -100, zoom: 2, w: 1000, h: 600 }, size)).toEqual({
      x: -200,
      y: -100,
      zoom: 2,
    });
  });

  it('fits a larger view into a smaller canvas, centred', () => {
    // The peer sees 2000 x 1200 world units at zoom 1; we are 1000 x 600, so zoom 0.5.
    const result = followViewport({ x: 0, y: 0, zoom: 1, w: 2000, h: 1200 }, size);
    expect(result.zoom).toBeCloseTo(0.5);
    // World centre (1000, 600) lands in the middle of our canvas.
    expect(result.x).toBeCloseTo(500 - 1000 * 0.5);
    expect(result.y).toBeCloseTo(300 - 600 * 0.5);
  });

  it('uses the tighter ratio when the shapes differ', () => {
    // 1000 x 1000 world units into 1000 x 600: height limits, zoom 0.6.
    expect(followViewport({ x: 0, y: 0, zoom: 1, w: 1000, h: 1000 }, size).zoom).toBeCloseTo(0.6);
  });

  it('clamps the zoom to 2% .. 800%', () => {
    expect(followViewport({ x: 0, y: 0, zoom: 0.001, w: 100000, h: 60000 }, size).zoom).toBe(0.02);
    expect(followViewport({ x: 0, y: 0, zoom: 8, w: 10, h: 6 }, size).zoom).toBe(8);
  });

  it('without a size follows at the same zoom and the same world centre', () => {
    expect(followViewport({ x: -300, y: 40, zoom: 1.5 }, size)).toEqual({
      x: -300,
      y: 40,
      zoom: 1.5,
    });
    expect(followViewport({ x: 0, y: 0, zoom: 100 }, size).zoom).toBe(8);
  });
});

describe('FollowController', () => {
  it('applies the first viewport and each update of the followed person', () => {
    const { follow, view } = setup();
    const peers = [peer('tom', { x: -100, y: -50, zoom: 1, w: 1000, h: 600 })];
    follow.start('tom', peers);
    expect(follow.following()).toBe('tom');
    expect(view()).toEqual({ x: -100, y: -50, zoom: 1 });
    follow.update([peer('tom', { x: -400, y: -50, zoom: 2, w: 1000, h: 600 })]);
    expect(view()).toEqual({ x: -400, y: -50, zoom: 2 });
  });

  it('does not touch the viewport for an update that changed nothing', () => {
    const { follow, view, set } = setup();
    const peers = [peer('tom', { x: -100, y: 0, zoom: 1 })];
    follow.start('tom', peers);
    set({ x: 5, y: 5, zoom: 1 });
    follow.update([peer('tom', { x: -100, y: 0, zoom: 1 })]);
    expect(view()).toEqual({ x: 5, y: 5, zoom: 1 });
  });

  it('does not start applying for a person without a viewport until one arrives', () => {
    const { follow, view } = setup();
    follow.start('tom', [peer('tom', null)]);
    expect(follow.following()).toBe('tom');
    expect(view()).toEqual({ x: 0, y: 0, zoom: 1 });
    follow.update([peer('tom', { x: -10, y: -20, zoom: 2 })]);
    expect(view()).toEqual({ x: -10, y: -20, zoom: 2 });
  });

  it('never follows yourself or an agent', () => {
    const { follow } = setup();
    follow.start(ME, [peer(ME, { x: 1, y: 1, zoom: 1 })]);
    expect(follow.following()).toBeNull();
    follow.start('bot', [peer('bot', { x: 1, y: 1, zoom: 1 }, { agent: true })]);
    expect(follow.following()).toBeNull();
    follow.start('nobody', []);
    expect(follow.following()).toBeNull();
  });

  it('stops when the person leaves', () => {
    const { follow } = setup();
    follow.start('tom', [peer('tom', { x: 0, y: 0, zoom: 1 })]);
    follow.update([peer('ana', { x: 0, y: 0, zoom: 1 })]);
    expect(follow.following()).toBeNull();
  });

  it('keeps following while one of their tabs is left', () => {
    const { follow, view } = setup();
    follow.start('tom', [
      peer('tom', null, { clientId: 1 }),
      peer('tom', { x: -7, y: 0, zoom: 1 }, { clientId: 2 }),
    ]);
    expect(view().x).toBe(-7);
    follow.update([peer('tom', { x: -9, y: 0, zoom: 1 }, { clientId: 2 })]);
    expect(view().x).toBe(-9);
  });

  it('stops on an own gesture, Esc or Stop, and then ignores updates', () => {
    for (const end of ['gesture', 'stop'] as const) {
      const { follow, view } = setup();
      follow.start('tom', [peer('tom', { x: -100, y: 0, zoom: 1 })]);
      follow[end]();
      expect(follow.following()).toBeNull();
      follow.update([peer('tom', { x: -999, y: 0, zoom: 1 })]);
      expect(view().x).toBe(-100);
    }
  });

  it('stops when the viewport changes by something else, not for its own writes', () => {
    const { follow, set } = setup();
    follow.start('tom', [peer('tom', { x: -100, y: 0, zoom: 1 })]);
    follow.update([peer('tom', { x: -200, y: 0, zoom: 1 })]);
    follow.viewportChanged(); // outside any controller write: an own pan or zoom
    expect(follow.following()).toBeNull();
    set({ x: 0, y: 0, zoom: 1 });
  });

  it('does not count its own write as a gesture', () => {
    let notify: () => void = () => undefined;
    let viewport = { x: 0, y: 0, zoom: 1 };
    const follow = new FollowController({
      selfUserId: ME,
      getViewport: () => viewport,
      setViewport: (next) => {
        viewport = next;
        notify(); // the store notifies synchronously
      },
      getSize: () => ({ width: 1000, height: 600 }),
    });
    notify = () => {
      follow.viewportChanged();
    };
    follow.start('tom', [peer('tom', { x: -100, y: 0, zoom: 1 })]);
    follow.update([peer('tom', { x: -300, y: 0, zoom: 1 })]);
    expect(follow.following()).toBe('tom');
    expect(viewport.x).toBe(-300);
  });

  it('toggles: a second start of the same person stops it, another person switches', () => {
    const { follow } = setup();
    const peers = [peer('tom', { x: 0, y: 0, zoom: 1 }), peer('ana', { x: 1, y: 0, zoom: 1 })];
    follow.toggle('tom', peers);
    expect(follow.following()).toBe('tom');
    follow.toggle('ana', peers);
    expect(follow.following()).toBe('ana');
    follow.toggle('ana', peers);
    expect(follow.following()).toBeNull();
  });

  it('tells subscribers when the state changes', () => {
    const { follow } = setup();
    const listener = vi.fn();
    follow.subscribe(listener);
    follow.start('tom', [peer('tom', null)]);
    expect(listener).toHaveBeenCalledTimes(1);
    follow.stop();
    expect(listener).toHaveBeenCalledTimes(2);
    follow.stop();
    expect(listener).toHaveBeenCalledTimes(2);
  });
});
