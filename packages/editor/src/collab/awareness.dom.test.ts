import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import { createMemoryNetwork } from '../testing/index.ts';
import { createPeer, positionOf, tick, type Peer } from './test-peer.ts';
import { jsonToYDoc, userSlot } from './index.ts';

const content = {
  type: 'doc',
  content: [
    { type: 'paragraph', content: [{ type: 'text', text: 'The first paragraph of the note' }] },
    { type: 'paragraph', content: [{ type: 'text', text: 'And a second one' }] },
  ],
};

// jsdom has no layout; ProseMirror asks ranges for their rectangles when it scrolls to a selection.
beforeAll(() => {
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

const peers: Peer[] = [];
afterEach(() => {
  for (const peer of peers.splice(0)) peer.destroy();
});

function pair(a: Parameters<typeof createPeer>[1] = {}, b: Parameters<typeof createPeer>[1] = {}) {
  const net = createMemoryNetwork();
  const one = createPeer(net, {
    ...a,
    seed: (doc) => {
      jsonToYDoc(content, doc);
    },
  });
  const two = createPeer(net, b);
  peers.push(one, two);
  return { net, a: one, b: two };
}

/** Puts B's selection (and focus) on `from`..`to` of its text, so it reaches awareness. */
function select(peer: Peer, from: number, to: number): void {
  // jsdom only focuses elements with a tabindex.
  peer.editor.view.dom.setAttribute('tabindex', '0');
  peer.editor.view.dom.focus();
  peer.editor.commands.setTextSelection({ from, to });
}

describe('awareness', () => {
  it('local state is exactly { user: { id, name } } before any selection', async () => {
    const { a } = pair({ user: { id: 'u-maya', name: 'Maya' } });
    await tick();
    expect(a.awareness.getLocalState()).toEqual({ user: { id: 'u-maya', name: 'Maya' } });
  });

  it('adds the colour only when it is a valid #rrggbb', async () => {
    const { a, b } = pair(
      { user: { id: 'u-1', name: 'One', color: '#1a2b3c' } },
      { user: { id: 'u-2', name: 'Two', color: 'var(--s1)' } },
    );
    await tick();
    expect(a.awareness.getLocalState()).toEqual({
      user: { id: 'u-1', name: 'One', color: '#1a2b3c' },
    });
    expect(b.awareness.getLocalState()).toEqual({ user: { id: 'u-2', name: 'Two' } });
    for (const bad of ['red', '#abc', '#12345g', 'transparent', 'rgb(0,0,0)']) {
      const net = createMemoryNetwork();
      const peer = createPeer(net, { user: { id: 'u-3', name: 'Three', color: bad } });
      peers.push(peer);
      expect(peer.awareness.getLocalState()).toEqual({ user: { id: 'u-3', name: 'Three' } });
    }
  });

  it("A sees B's caret with B's name and the slot derived from B's id", async () => {
    const { a, b } = pair(
      { user: { id: 'u-maya', name: 'Maya' } },
      { user: { id: 'u-noor', name: 'Noor' } },
    );
    await tick();
    const from = positionOf(b.editor, 'first');
    select(b, from, from);
    await tick();

    const caret = a.editor.view.dom.querySelector<HTMLElement>('.wrapt-caret');
    expect(caret).not.toBeNull();
    expect(caret?.textContent).toContain('Noor');
    expect(caret?.dataset['slot']).toBe(userSlot('u-noor'));
    const border = caret?.style.getPropertyValue('border-color');
    expect(border).toBe(`var(--${userSlot('u-noor')})`);
    expect(border).not.toBe('transparent');
    expect(caret?.querySelector<HTMLElement>('.wrapt-caret__label')?.style.backgroundColor).toBe(
      `var(--${userSlot('u-noor')})`,
    );
    // B does not draw its own caret.
    expect(b.editor.view.dom.querySelector('.wrapt-caret')).toBeNull();
  });

  it('every client derives the same slot from the same id', async () => {
    const { a, b } = pair(
      { user: { id: 'u-maya', name: 'Maya' } },
      { user: { id: 'u-noor', name: 'Noor' } },
    );
    await tick();
    // Only one editor has focus in jsdom: A first, then B.
    const second = positionOf(a.editor, 'second');
    select(a, second, second);
    await tick();
    const seenOnB = b.editor.view.dom.querySelector<HTMLElement>('.wrapt-caret')?.dataset['slot'];
    const first = positionOf(b.editor, 'first');
    select(b, first, first);
    await tick();
    const seenOnA = a.editor.view.dom.querySelector<HTMLElement>('.wrapt-caret')?.dataset['slot'];
    expect(seenOnB).toBe(userSlot('u-maya'));
    expect(seenOnA).toBe(userSlot('u-noor'));
    expect(userSlot('u-maya')).toMatch(/^s[1-6]$/);
  });

  it('slots spread over s1..s6 and are stable', () => {
    const slots = new Set(Array.from({ length: 60 }, (_, i) => userSlot(`user-${String(i)}`)));
    expect(slots).toEqual(new Set(['s1', 's2', 's3', 's4', 's5', 's6']));
    expect(userSlot('same')).toBe(userSlot('same'));
  });

  it("B's selection is decorated in A with the same slot", async () => {
    const { a, b } = pair(
      { user: { id: 'u-maya', name: 'Maya' } },
      { user: { id: 'u-noor', name: 'Noor' } },
    );
    await tick();
    const from = positionOf(b.editor, 'first');
    select(b, from, from + 5);
    await tick();
    const selection = a.editor.view.dom.querySelector<HTMLElement>('.wrapt-selection');
    expect(selection).not.toBeNull();
    expect(selection?.dataset['slot']).toBe(userSlot('u-noor'));
    expect(selection?.style.getPropertyValue('--collab-slot')).toBe(`var(--${userSlot('u-noor')})`);
    expect(selection?.textContent).toBe('first');
  });

  it('a valid colour from the host wins over the slot', async () => {
    const { a, b } = pair(
      { user: { id: 'u-maya', name: 'Maya' } },
      { user: { id: 'u-noor', name: 'Noor', color: '#12ab34' } },
    );
    await tick();
    const from = positionOf(b.editor, 'first');
    select(b, from, from + 3);
    await tick();
    const caret = a.editor.view.dom.querySelector<HTMLElement>('.wrapt-caret');
    expect(caret?.style.getPropertyValue('border-color')).toMatch(/#12ab34|rgb\(18, 171, 52\)/);
    expect(
      a.editor.view.dom
        .querySelector<HTMLElement>('.wrapt-selection')
        ?.style.getPropertyValue('--collab-slot'),
    ).toBe('#12ab34');
  });

  it('caret and selection disappear when B disconnects', async () => {
    const { a, b } = pair(
      { user: { id: 'u-maya', name: 'Maya' } },
      { user: { id: 'u-noor', name: 'Noor' } },
    );
    await tick();
    const from = positionOf(b.editor, 'first');
    select(b, from, from + 5);
    await tick();
    expect(a.editor.view.dom.querySelector('.wrapt-caret')).not.toBeNull();
    expect(a.editor.view.dom.querySelector('.wrapt-selection')).not.toBeNull();

    b.connection.destroy();
    await tick();
    expect(a.awareness.getStates().has(b.doc.clientID)).toBe(false);
    expect(a.editor.view.dom.querySelector('.wrapt-caret')).toBeNull();
    expect(a.editor.view.dom.querySelector('.wrapt-selection')).toBeNull();
  });

  it('caret disappears when B only loses focus', async () => {
    const { a, b } = pair(
      { user: { id: 'u-maya', name: 'Maya' } },
      { user: { id: 'u-noor', name: 'Noor' } },
    );
    await tick();
    const from = positionOf(b.editor, 'first');
    select(b, from, from);
    await tick();
    expect(a.editor.view.dom.querySelector('.wrapt-caret')).not.toBeNull();
    b.editor.view.dom.blur();
    await tick();
    expect(a.editor.view.dom.querySelector('.wrapt-caret')).toBeNull();
  });
});
