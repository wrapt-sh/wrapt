import axe from 'axe-core';
import { act, fireEvent, render, screen, within } from '@testing-library/react';
import { applyAwarenessUpdate, Awareness, encodeAwarenessUpdate } from 'y-protocols/awareness';
import * as Y from 'yjs';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { FollowBanner } from '../components/shell/FollowBanner';
import { PresenceAvatars } from '../components/shell/PresenceAvatars';
import { BoardUi } from './board-ui';
import { Cursors } from './Cursors';
import { userHue } from './presence';
import { fakeSession, itemId, makeBoardStore, pointerAt } from './test-support';

const maya = { id: '0192f3a0-0000-7000-8000-000000000001', name: 'Maya Lind' };
const tom = { id: '0192f3a0-0000-7000-8000-000000000002', name: 'Tom Becker' };
const ana = { id: '0192f3a0-0000-7000-8000-000000000003', name: 'Ana Ruiz' };

function remote(user: { id: string; name: string }): Awareness {
  const awareness = new Awareness(new Y.Doc());
  awareness.setLocalStateField('user', user);
  return awareness;
}

function deliver(local: Awareness, from: Awareness): void {
  act(() => {
    applyAwarenessUpdate(local, encodeAwarenessUpdate(from, [from.clientID]), 'test');
  });
}

function setup() {
  const store = makeBoardStore([
    { n: 1, x: 100, y: 100, w: 150, h: 150 },
    { n: 2, x: 400, y: 100, w: 150, h: 150 },
  ]);
  const awareness = new Awareness(store.doc);
  awareness.setLocalStateField('user', maya);
  const ui = new BoardUi({ ...fakeSession(store), awareness }, {}, false);
  ui.setReadOnly(false);
  return { store, awareness, ui };
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2026-10-31T10:00:00Z'));
});
afterEach(() => {
  vi.useRealTimers();
});

describe('remote cursors and selections (BD3 T6)', () => {
  it('draws a named cursor in the person colour at their world point, in screen space', () => {
    const { store, awareness, ui } = setup();
    store.setViewport({ x: 50, y: 20, zoom: 2 });
    render(<Cursors ui={ui} />);
    const peer = remote(tom);
    peer.setLocalStateField('cursor', { x: 100, y: 40 });
    deliver(awareness, peer);
    const cursor = document.querySelector<HTMLElement>('[data-slot="peer-cursor"]');
    expect(cursor).not.toBeNull();
    expect(cursor).toHaveStyle({ left: '250px', top: '100px' });
    expect(cursor?.style.getPropertyValue('--h')).toBe(String(userHue(tom.id)));
    expect(within(cursor as HTMLElement).getByText('Tom')).toBeInTheDocument();
  });

  it('outlines what a person has selected, in their colour, following zoom', () => {
    const { store, awareness, ui } = setup();
    store.setViewport({ x: 0, y: 0, zoom: 0.5 });
    render(<Cursors ui={ui} />);
    const peer = remote(tom);
    peer.setLocalStateField('selection', [itemId(2), 'missing']);
    deliver(awareness, peer);
    const outlines = document.querySelectorAll<HTMLElement>('[data-slot="peer-selection"]');
    expect(outlines).toHaveLength(1);
    expect(outlines[0]).toHaveAttribute('data-item', itemId(2));
    expect(outlines[0]).toHaveStyle({ left: '200px', top: '50px', width: '75px', height: '75px' });
    expect(outlines[0]?.style.getPropertyValue('--h')).toBe(String(userHue(tom.id)));
  });

  it('shows two people at once and removes a person who leaves', () => {
    const { awareness, ui } = setup();
    render(<Cursors ui={ui} />);
    const a = remote(tom);
    const b = remote(ana);
    a.setLocalStateField('cursor', { x: 1, y: 1 });
    b.setLocalStateField('cursor', { x: 9, y: 9 });
    deliver(awareness, a);
    deliver(awareness, b);
    expect(document.querySelectorAll('[data-slot="peer-cursor"]')).toHaveLength(2);
    a.setLocalState(null);
    deliver(awareness, a);
    expect(document.querySelectorAll('[data-slot="peer-cursor"]')).toHaveLength(1);
  });

  it('lets a still cursor expire and brings it back when it moves', () => {
    const { awareness, ui } = setup();
    render(<Cursors ui={ui} />);
    const peer = remote(tom);
    peer.setLocalStateField('cursor', { x: 1, y: 1 });
    deliver(awareness, peer);
    expect(document.querySelector('[data-slot="peer-cursor"]')).not.toBeNull();
    act(() => {
      vi.advanceTimersByTime(10_100);
    });
    expect(document.querySelector('[data-slot="peer-cursor"]')).toBeNull();
    peer.setLocalStateField('cursor', { x: 2, y: 2 });
    deliver(awareness, peer);
    expect(document.querySelector('[data-slot="peer-cursor"]')).not.toBeNull();
  });

  it('is hidden from assistive technology and never takes the pointer', () => {
    const { ui } = setup();
    render(<Cursors ui={ui} />);
    const layer = document.querySelector('[data-slot="presence"]');
    expect(layer).toHaveAttribute('aria-hidden', 'true');
    expect(layer).toHaveClass('pointer-events-none');
  });
});

describe('publishing the local presence (BD3 T6)', () => {
  it('sends the pointer position throttled to 50 ms and the selection', () => {
    const { store, awareness, ui } = setup();
    render(<Cursors ui={ui} />);
    ui.pointer(pointerAt('move', { x: 10, y: 20 }));
    expect(awareness.getLocalState()?.['cursor']).toEqual({ x: 10, y: 20 });
    ui.pointer(pointerAt('move', { x: 30, y: 40 }));
    ui.pointer(pointerAt('move', { x: 50, y: 60 }));
    expect(awareness.getLocalState()?.['cursor']).toEqual({ x: 10, y: 20 });
    act(() => {
      vi.advanceTimersByTime(50);
    });
    expect(awareness.getLocalState()?.['cursor']).toEqual({ x: 50, y: 60 });
    act(() => {
      store.select([itemId(1)]);
    });
    expect(awareness.getLocalState()?.['selection']).toEqual([itemId(1)]);
  });

  it('sends null when the pointer leaves the canvas', () => {
    const { awareness, ui } = setup();
    render(<Cursors ui={ui} />);
    ui.pointer(pointerAt('move', { x: 10, y: 20 }));
    act(() => {
      vi.advanceTimersByTime(60);
    });
    ui.pointerLeft();
    expect(awareness.getLocalState()?.['cursor']).toBeNull();
  });

  it('clears the cursor and the selection when the board closes', () => {
    const { awareness, ui } = setup();
    const view = render(<Cursors ui={ui} />);
    ui.pointer(pointerAt('move', { x: 10, y: 20 }));
    view.unmount();
    expect(awareness.getLocalState()?.['cursor']).toBeNull();
    expect(awareness.getLocalState()?.['selection']).toEqual([]);
  });
});

describe('the avatars of the people on the board (BD3 T6)', () => {
  it('lists you first and the others, each once, with their names', () => {
    const { awareness, ui } = setup();
    render(<PresenceAvatars ui={ui} />);
    expect(screen.getByRole('list', { name: 'People on this board' })).toBeInTheDocument();
    const tab1 = remote(tom);
    const tab2 = remote(tom);
    deliver(awareness, tab1);
    deliver(awareness, tab2);
    deliver(awareness, remote(ana));
    const names = screen.getAllByRole('listitem').map((li) => li.textContent);
    expect(names).toEqual(['Maya Lind', 'Tom Becker', 'Ana Ruiz']);
    expect(screen.getAllByRole('listitem')[0]).toHaveAttribute('title', 'Maya Lind (you)');
    expect(screen.getAllByRole('listitem')[1]).toHaveAttribute('title', 'Tom Becker');
  });

  it('does not list the local person twice when another tab of theirs is open', () => {
    const { awareness, ui } = setup();
    render(<PresenceAvatars ui={ui} />);
    deliver(awareness, remote(maya));
    expect(screen.getAllByRole('listitem')).toHaveLength(1);
  });

  it('shows five faces and counts the rest', () => {
    const { awareness, ui } = setup();
    render(<PresenceAvatars ui={ui} />);
    for (let n = 0; n < 6; n += 1) {
      deliver(
        awareness,
        remote({
          id: `0192f3a0-0000-7000-8000-0000000001${String(n)}0`,
          name: `Guest ${String(n)}`,
        }),
      );
    }
    const items = screen.getAllByRole('listitem');
    expect(items).toHaveLength(6);
    expect(items[5]).toHaveTextContent('+2');
    expect(items[5]).toHaveAttribute('title', 'Guest 4, Guest 5');
  });

  it('gives the avatar the hue of the person, the one their cursor has', () => {
    const { ui } = setup();
    render(<PresenceAvatars ui={ui} />);
    const avatar = document.querySelector<HTMLElement>('[data-avatar]');
    expect(avatar?.style.getPropertyValue('--av-h')).toBe(String(userHue(maya.id)));
  });
});

describe('following a person (BD7b C5)', () => {
  function board(ui: BoardUi) {
    return render(
      <div data-slot="board-canvas">
        <PresenceAvatars ui={ui} />
        <Cursors ui={ui} />
        <FollowBanner ui={ui} />
      </div>,
    );
  }

  it('makes each other person a named toggle button and not you', () => {
    const { awareness, ui } = setup();
    board(ui);
    deliver(awareness, remote(tom));
    expect(screen.queryByRole('button', { name: /Maya/ })).toBeNull();
    const button = screen.getByRole('button', { name: 'Follow Tom Becker' });
    expect(button).toHaveAttribute('aria-pressed', 'false');
    expect(screen.queryByText(tom.id)).toBeNull();
  });

  it('does not offer to follow an agent', () => {
    const { awareness, ui } = setup();
    board(ui);
    const bot = new Awareness(new Y.Doc());
    bot.setLocalStateField('user', { id: ana.id, name: 'Planner', kind: 'agent' });
    deliver(awareness, bot);
    expect(screen.queryByRole('button', { name: /Planner/ })).toBeNull();
  });

  it('follows on click: presses the button, shows the banner and mirrors the view', () => {
    const { store, awareness, ui } = setup();
    board(ui);
    const peer = remote(tom);
    peer.setLocalStateField('viewport', { x: -300, y: -100, zoom: 2 });
    deliver(awareness, peer);
    fireEvent.click(screen.getByRole('button', { name: 'Follow Tom Becker' }));
    expect(store.viewport).toEqual({ x: -300, y: -100, zoom: 2 });
    const button = screen.getByRole('button', { name: 'Stop following Tom Becker' });
    expect(button).toHaveAttribute('aria-pressed', 'true');
    const banner = screen.getByRole('status');
    expect(banner).toHaveTextContent('Following Tom');
    expect(banner).not.toHaveTextContent('Becker');
    expect(banner).toHaveTextContent('Esc');
    expect(banner.style.getPropertyValue('--h')).toBe(String(userHue(tom.id)));
    peer.setLocalStateField('viewport', { x: 0, y: 0, zoom: 1 });
    deliver(awareness, peer);
    expect(store.viewport).toEqual({ x: 0, y: 0, zoom: 1 });
  });

  it('stops on the Stop button, the avatar again, Esc, a wheel and a pointer down', () => {
    const { awareness, ui } = setup();
    board(ui);
    const peer = remote(tom);
    peer.setLocalStateField('viewport', { x: 0, y: 0, zoom: 1 });
    deliver(awareness, peer);
    const start = (): void => {
      fireEvent.click(screen.getByRole('button', { name: 'Follow Tom Becker' }));
      expect(screen.getByRole('status')).toBeInTheDocument();
    };
    const canvas = document.querySelector('[data-slot="board-canvas"]') as HTMLElement;
    start();
    fireEvent.click(screen.getByRole('button', { name: 'Stop' }));
    expect(screen.queryByRole('status')).toBeNull();
    start();
    fireEvent.click(screen.getByRole('button', { name: 'Stop following Tom Becker' }));
    expect(screen.queryByRole('status')).toBeNull();
    start();
    fireEvent.keyDown(document.body, { key: 'Escape' });
    expect(screen.queryByRole('status')).toBeNull();
    start();
    fireEvent.wheel(canvas, { deltaY: 10 });
    expect(screen.queryByRole('status')).toBeNull();
    start();
    fireEvent.pointerDown(canvas);
    expect(screen.queryByRole('status')).toBeNull();
    expect(screen.getByRole('button', { name: 'Follow Tom Becker' })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
  });

  it('stops on an own pan or zoom and when the person leaves', () => {
    const { store, awareness, ui } = setup();
    board(ui);
    const peer = remote(tom);
    peer.setLocalStateField('viewport', { x: 0, y: 0, zoom: 1 });
    deliver(awareness, peer);
    fireEvent.click(screen.getByRole('button', { name: 'Follow Tom Becker' }));
    act(() => {
      store.setViewport({ x: 40, y: 0, zoom: 1 });
    });
    expect(screen.queryByRole('status')).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Follow Tom Becker' }));
    expect(screen.getByRole('status')).toBeInTheDocument();
    peer.setLocalState(null);
    deliver(awareness, peer);
    expect(screen.queryByRole('status')).toBeNull();
  });

  it('keeps following when something other than the viewport changes in the store', () => {
    const { store, awareness, ui } = setup();
    board(ui);
    const peer = remote(tom);
    peer.setLocalStateField('viewport', { x: 0, y: 0, zoom: 1 });
    deliver(awareness, peer);
    fireEvent.click(screen.getByRole('button', { name: 'Follow Tom Becker' }));
    act(() => {
      store.select([itemId(1)]);
    });
    expect(screen.getByRole('status')).toBeInTheDocument();
  });

  it('publishes the own viewport and canvas size on every viewport change', () => {
    const { store, awareness, ui } = setup();
    board(ui);
    act(() => {
      ui.setSize({ width: 800, height: 500 });
    });
    act(() => {
      store.setViewport({ x: 5, y: 6, zoom: 1.25 });
    });
    expect(awareness.getLocalState()?.['viewport']).toEqual({
      x: 5,
      y: 6,
      zoom: 1.25,
      w: 800,
      h: 500,
    });
  });

  it('has no accessibility violations with the banner showing', async () => {
    const { awareness, ui } = setup();
    const view = board(ui);
    const peer = remote(tom);
    peer.setLocalStateField('viewport', { x: 0, y: 0, zoom: 1 });
    deliver(awareness, peer);
    fireEvent.click(screen.getByRole('button', { name: 'Follow Tom Becker' }));
    vi.useRealTimers();
    const results = await axe.run(view.container, {
      rules: { 'color-contrast': { enabled: false } },
    });
    expect(
      results.violations.filter((v) => v.impact === 'critical' || v.impact === 'serious'),
    ).toEqual([]);
  });
});
