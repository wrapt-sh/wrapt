import { setItemText, STICKY_COLORS, STICKY_NAMES, type WorldRect } from '@wrapt/board-engine';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ItemLayer, ITEM_VIEWS } from './ItemLayer';
import { Card } from './items/Card';
import { Image } from './items/Image';
import type { ItemViewProps } from './items/Item';
import { Shape } from './items/Shape';
import { Sticky } from './items/Sticky';
import { Text } from './items/Text';
import { boardItem, fakeUi, itemId, makeBoardStore } from './test-support';

/** How jsdom writes a colour back (hex becomes rgb()), so tests compare like with like. */
function asCss(color: string | undefined): string {
  const probe = document.createElement('div');
  probe.style.background = color ?? '';
  return probe.style.background;
}

const RECT: WorldRect = { x: 40, y: 60, w: 150, h: 150, r: 0 };

function view(over: Partial<ItemViewProps> & Pick<ItemViewProps, 'item'>): ItemViewProps {
  return { rect: RECT, selected: false, editing: false, ...over };
}

describe('item views (BD3 T4)', () => {
  it('renders a sticky as the mockup does: bi bi-sticky, colour, position, text', () => {
    const { container } = render(
      <Sticky
        {...view({ item: boardItem({ t: 'sticky', s: { fill: 'light_green' }, text: 'Ship it' }) })}
      />,
    );
    const el = container.querySelector<HTMLElement>('.bi.bi-sticky');
    expect(el).not.toBeNull();
    expect(el?.dataset['bi']).toBe(itemId(1));
    expect(el?.style.left).toBe('40px');
    expect(el?.style.top).toBe('60px');
    expect(el?.style.width).toBe('150px');
    expect(el?.style.height).toBe('150px');
    expect(el?.style.background).toBe(asCss(STICKY_COLORS['light_green']));
    expect(el?.querySelector('.bi-tx')?.textContent).toBe('Ship it');
    expect(el?.classList.contains('sel')).toBe(false);
  });

  it.each(STICKY_NAMES)('gives the sticky %s its colour in the DOM', (name) => {
    const { container } = render(
      <Sticky {...view({ item: boardItem({ t: 'sticky', s: { fill: name } }) })} />,
    );
    const el = container.querySelector<HTMLElement>('.bi-sticky');
    expect(el?.style.background).toBe(asCss(STICKY_COLORS[name]));
  });

  it('turns the text white on the dark stickies only', () => {
    const dark = render(
      <Sticky {...view({ item: boardItem({ t: 'sticky', s: { fill: 'dark_blue' } }) })} />,
    );
    expect(dark.container.querySelector<HTMLElement>('.bi-sticky')?.style.color).toBe(
      'rgb(255, 255, 255)',
    );
    dark.unmount();
    const light = render(
      <Sticky {...view({ item: boardItem({ t: 'sticky', s: { fill: 'yellow' } }) })} />,
    );
    expect(light.container.querySelector<HTMLElement>('.bi-sticky')?.style.color).not.toBe(
      'rgb(255, 255, 255)',
    );
  });

  it('marks the selected and the locked states', () => {
    const { container } = render(
      <Sticky {...view({ item: boardItem({ t: 'sticky', lock: true }), selected: true })} />,
    );
    const el = container.querySelector<HTMLElement>('.bi-sticky');
    expect(el?.classList.contains('sel')).toBe(true);
    expect(el?.classList.contains('locked')).toBe(true);
    expect(el?.dataset['selected']).toBe('true');
    expect(el?.dataset['locked']).toBe('true');
  });

  it('rotates by the item rotation about its centre', () => {
    const { container } = render(
      <Sticky {...view({ item: boardItem({ t: 'sticky' }), rect: { ...RECT, r: 30 } })} />,
    );
    expect(container.querySelector<HTMLElement>('.bi-sticky')?.style.transform).toBe(
      'rotate(30deg)',
    );
  });

  it('renders text with its font size', () => {
    const { container } = render(
      <Text {...view({ item: boardItem({ t: 'text', s: { fs: 28 }, text: 'Heading' }) })} />,
    );
    const el = container.querySelector<HTMLElement>('.bi.bi-text');
    expect(el?.style.fontSize).toBe('28px');
    expect(el?.querySelector('.bi-tx')?.textContent).toBe('Heading');
  });

  it('renders a shape with its outline layer and kind class', () => {
    const { container } = render(
      <Shape
        {...view({ item: boardItem({ t: 'shape', s: { shape: 'ellipse' }, text: 'Idea' }) })}
      />,
    );
    const el = container.querySelector<HTMLElement>('.bi.bi-shape');
    expect(el?.classList.contains('sh-ellipse')).toBe(true);
    expect(el?.querySelector('.bi-shp')).not.toBeNull();
    expect(el?.querySelector('.bi-tx')?.textContent).toBe('Idea');
  });

  it('clips a triangle instead of bordering it', () => {
    const { container } = render(
      <Shape {...view({ item: boardItem({ t: 'shape', s: { shape: 'triangle' } }) })} />,
    );
    expect(container.querySelector<HTMLElement>('.bi-shp')?.style.clipPath).toContain('polygon');
  });

  it('renders a card with its title, body and the Card tag', () => {
    const { container } = render(
      <Card
        {...view({
          item: boardItem({ t: 'card', d: { title: 'Action item' }, text: 'Agree the rota' }),
        })}
      />,
    );
    const el = container.querySelector('.bi.bi-card');
    expect(el?.querySelector('.bi-ct')?.textContent).toBe('Action item');
    expect(el?.querySelector('.bi-tx')?.textContent).toBe('Agree the rota');
    expect(el?.querySelector('.bi-cs .tag')?.textContent).toBe('Card');
  });

  it('shows the text of a card without a title as its title', () => {
    const { container } = render(
      <Card {...view({ item: boardItem({ t: 'card', text: 'Just a note' }) })} />,
    );
    expect(container.querySelectorAll('.bi-ct')).toHaveLength(1);
    expect(container.querySelector('.bi-ct')?.textContent).toBe('Just a note');
  });

  it('renders an image from the files service with its caption', () => {
    const { container } = render(
      <Image
        {...view({
          item: boardItem({ t: 'image', d: { file: 'abc', alt: 'Floor plan' }, text: 'Level 2' }),
        })}
      />,
    );
    const img = container.querySelector('img');
    expect(img?.getAttribute('src')).toBe('/api/v1/files/abc/content');
    expect(img?.getAttribute('alt')).toBe('Floor plan');
    expect(container.querySelector('[data-slot="image-caption"]')?.textContent).toBe('Level 2');
  });

  it('shows a placeholder with the name when the file does not load', () => {
    const { container } = render(
      <Image
        {...view({ item: boardItem({ t: 'image', d: { file: 'gone', name: 'old.png' } }) })}
      />,
    );
    const img = container.querySelector('img');
    expect(img).not.toBeNull();
    if (img) fireEvent.error(img);
    expect(container.querySelector('img')).toBeNull();
    expect(container.querySelector('[data-slot="image-broken"]')?.textContent).toBe(
      'old.png (unavailable)',
    );
  });

  it('shows a placeholder for an image without a file', () => {
    const { container } = render(<Image {...view({ item: boardItem({ t: 'image' }) })} />);
    expect(container.querySelector('[data-slot="image-broken"]')?.textContent).toBe(
      'Image unavailable',
    );
  });

  it('draws the box types here and frames too; connectors are drawn by the connector layer', () => {
    expect(Object.keys(ITEM_VIEWS).sort()).toEqual([
      'card',
      'embed',
      'file',
      'frame',
      'image',
      'ref_card',
      'shape',
      'sticky',
      'stroke',
      'table',
      'text',
    ]);
  });
});

describe('the item layer', () => {
  const board = () =>
    makeBoardStore([
      { n: 1, x: 100, y: 100, text: 'one' },
      { n: 2, t: 'text', x: 300, y: 100, text: 'two' },
      { n: 3, t: 'frame', x: 0, y: 0, w: 600, h: 400 },
      {
        n: 4,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { a: { x: 10, y: 10 }, b: { x: 300, y: 300 }, shape: 'straight' },
      },
    ]);

  it('mounts the ids it is given: connectors as their own SVG, frames as boxes behind the rest', () => {
    const store = board();
    const ui = fakeUi(store);
    const { container } = render(
      <ItemLayer ui={ui} ids={[itemId(3), itemId(1), itemId(4), itemId(2)]} />,
    );
    expect(
      [...container.querySelectorAll('[data-bi]')].map((e) => e.getAttribute('data-bi')),
    ).toEqual([itemId(3), itemId(1), itemId(4), itemId(2)]);
  });

  it('puts a child of a frame at its world position', () => {
    const store = makeBoardStore([
      { n: 1, t: 'frame', x: 200, y: 100, w: 500, h: 400 },
      { n: 2, x: 20, y: 30, parent: 1 },
    ]);
    const { container } = render(<ItemLayer ui={fakeUi(store)} ids={[itemId(2)]} />);
    const el = container.querySelector<HTMLElement>(`[data-bi="${itemId(2)}"]`);
    expect(el?.style.left).toBe('220px');
    expect(el?.style.top).toBe('130px');
  });

  it('follows the selection', () => {
    const store = board();
    const ui = fakeUi(store);
    const { container } = render(<ItemLayer ui={ui} ids={[itemId(1), itemId(2)]} />);
    expect(container.querySelectorAll('.sel')).toHaveLength(0);
    act(() => {
      store.select([itemId(2)]);
    });
    expect(container.querySelector('.sel')?.getAttribute('data-bi')).toBe(itemId(2));
  });

  it('shows the engine ghost of a dragged item without touching the document', () => {
    const store = board();
    const ui = fakeUi(store);
    const { container } = render(<ItemLayer ui={ui} ids={[itemId(1)]} />);
    act(() => {
      ui.preview.set({
        ghosts: [{ id: itemId(1), rect: { x: 500, y: 250, w: 100, h: 100 }, rotation: 15 }],
        guides: [],
        marquee: null,
        connectorPreview: null,
        handles: [],
      });
    });
    const el = container.querySelector<HTMLElement>(`[data-bi="${itemId(1)}"]`);
    expect(el?.style.left).toBe('500px');
    expect(el?.style.transform).toBe('rotate(15deg)');
    expect(store.item(itemId(1))?.g.slice(0, 2)).toEqual([100, 100]);
  });

  it('re-renders an item when its text changes elsewhere', () => {
    const store = board();
    const ui = fakeUi(store);
    render(<ItemLayer ui={ui} ids={[itemId(1)]} />);
    expect(screen.getByText('one')).toBeInTheDocument();
    act(() => {
      setItemText(store, itemId(1), 'changed');
    });
    expect(screen.getByText('changed')).toBeInTheDocument();
    expect(screen.queryByText('one')).toBeNull();
  });
});
