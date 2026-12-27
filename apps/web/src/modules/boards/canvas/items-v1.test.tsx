import { act, fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it, vi } from 'vitest';
import type { WorldRect } from '@wrapt/board-engine';
import type { EmbedStatus } from './board-ui';
import { ItemLayer } from './ItemLayer';
import { Embed } from './items/Embed';
import { FileCard, fileKindLabel } from './items/FileCard';
import type { ItemViewProps } from './items/Item';
import { Shape } from './items/Shape';
import { Stroke } from './items/Stroke';
import { Table } from './items/Table';
import { boardItem, fakeUi, itemId, makeBoardStore, type TestItem } from './test-support';
import { BoardUiContext } from './ui-hooks';

const RECT: WorldRect = { x: 40, y: 60, w: 330, h: 114, r: 0 };

function view(over: Partial<ItemViewProps> & Pick<ItemViewProps, 'item'>): ItemViewProps {
  return { rect: RECT, selected: false, editing: false, ...over };
}

const CELLS = [
  ['Experiment', 'Owner', 'Status'],
  ['Annual first', 'Maya', 'Running'],
  ['Usage tiers', 'Sofia', 'Draft'],
];
const TABLE: TestItem = {
  n: 1,
  t: 'table',
  x: 0,
  y: 0,
  w: 330,
  h: 114,
  d: { cells: CELLS },
};

function tableUi(items: TestItem[] = [TABLE], readOnly = false) {
  const store = makeBoardStore(items);
  const ui = fakeUi(store, {}, readOnly);
  const item = store.item(itemId(1));
  if (!item) throw new Error('no item');
  return { store, ui, item };
}

describe('the pen stroke view (BD7a)', () => {
  it('maps the points from the base space into the box and keeps the line width', () => {
    const item = boardItem({
      t: 'stroke',
      s: { color: '#3b6fd8', width: 6 },
      d: { pts: [0, 0, 50, 20, 100, 0], bw: 100, bh: 20 },
    });
    const rect: WorldRect = { ...RECT, w: 300, h: 40 };
    const { container } = render(<Stroke {...view({ item, rect })} />);
    const el = container.querySelector<HTMLElement>('.bi.bi-stroke');
    expect(el?.dataset['type']).toBe('stroke');
    const svg = el?.querySelector('svg');
    expect(svg?.getAttribute('viewBox')).toBe('0 0 300 40');
    const line = svg?.querySelector('polyline');
    expect(line?.getAttribute('points')).toBe('0,0 150,40 300,0');
    expect(line?.getAttribute('stroke')).toBe('#3b6fd8');
    expect(line?.getAttribute('stroke-width')).toBe('6');
  });

  it('keeps the dot radius when the box is resized', () => {
    const item = boardItem({ t: 'stroke', d: { pts: [5, 5], bw: 10, bh: 10 } });
    const rect: WorldRect = { ...RECT, w: 100, h: 50 };
    const { container } = render(<Stroke {...view({ item, rect })} />);
    expect(container.querySelector('polyline')).toBeNull();
    const dot = container.querySelector('circle');
    expect(dot?.getAttribute('cx')).toBe('50');
    expect(dot?.getAttribute('cy')).toBe('25');
    expect(dot?.getAttribute('r')).toBe('1.5');
  });

  it('uses the theme ink by default and draws a single point as a dot', () => {
    const item = boardItem({ t: 'stroke', d: { pts: [5, 5], bw: 10, bh: 10 } });
    const { container } = render(<Stroke {...view({ item })} />);
    expect(container.querySelector('polyline')).toBeNull();
    const dot = container.querySelector('circle');
    expect(dot?.getAttribute('fill')).toBe('var(--fg)');
    expect(dot?.getAttribute('r')).toBe('1.5');
  });

  it('draws nothing for a stroke without usable points, and does not throw', () => {
    const item = boardItem({ t: 'stroke', d: { pts: 'nope' } });
    const { container } = render(<Stroke {...view({ item })} />);
    expect(container.querySelector('polyline')?.getAttribute('points')).toBe('');
  });
});

describe('the table view (BD7a)', () => {
  it('renders the rows, the header row as th, and the column weights as widths', () => {
    const item = boardItem({
      t: 'table',
      d: { cells: CELLS, widths: [100, 50, 50] },
    });
    const { container } = render(<Table {...view({ item })} />);
    expect(container.querySelector('.bi.bi-table')).not.toBeNull();
    expect(container.querySelectorAll('th')).toHaveLength(3);
    expect(container.querySelectorAll('td')).toHaveLength(6);
    expect(screen.getByText('Annual first')).toBeInTheDocument();
    const widths = Array.from(container.querySelectorAll<HTMLElement>('col')).map(
      (col) => col.style.width,
    );
    expect(widths).toEqual(['50%', '25%', '25%']);
  });

  it('has no header row when the style says so, and reads a broken table as one empty cell', () => {
    const headless = boardItem({ t: 'table', s: { header: false }, d: { cells: CELLS } });
    const noHeader = render(<Table {...view({ item: headless })} />);
    expect(noHeader.container.querySelectorAll('th')).toHaveLength(0);
    noHeader.unmount();
    const wrong = boardItem({ t: 'table', d: { cells: 'x' } });
    const broken = render(<Table {...view({ item: wrong })} />);
    expect(broken.container.querySelectorAll('td, th')).toHaveLength(1);
  });

  it('edits a cell on a double click: Enter writes it once, one undo step', async () => {
    const { store, ui, item } = tableUi();
    render(
      <BoardUiContext value={ui}>
        <Table {...view({ item })} />
      </BoardUiContext>,
    );
    fireEvent.doubleClick(screen.getByText('Maya'));
    const input = screen.getByRole('textbox', { name: 'Cell text' });
    expect(input).toHaveAttribute('data-bd-editor');
    expect(input).toHaveValue('Maya');
    await userEvent.clear(input);
    await userEvent.type(input, 'Daniel{Enter}');
    expect(screen.queryByRole('textbox', { name: 'Cell text' })).toBeNull();
    const cells = store.item(itemId(1))?.d['cells'] as string[][];
    expect(cells[1]).toEqual(['Annual first', 'Daniel', 'Running']);
    expect(store.undo()).toBe(true);
    expect((store.item(itemId(1))?.d['cells'] as string[][])[1]?.[1]).toBe('Maya');
    expect(store.canUndo).toBe(false);
  });

  it('writes the cell when it loses the focus, and throws the edit away on Escape', async () => {
    const { store, ui, item } = tableUi();
    render(
      <BoardUiContext value={ui}>
        <Table {...view({ item })} />
      </BoardUiContext>,
    );
    fireEvent.doubleClick(screen.getByText('Draft'));
    await userEvent.clear(screen.getByRole('textbox', { name: 'Cell text' }));
    await userEvent.type(screen.getByRole('textbox', { name: 'Cell text' }), 'Done');
    act(() => {
      screen.getByRole('textbox', { name: 'Cell text' }).blur();
    });
    expect((store.item(itemId(1))?.d['cells'] as string[][])[2]?.[2]).toBe('Done');

    fireEvent.doubleClick(screen.getByText('Sofia'));
    await userEvent.type(screen.getByRole('textbox', { name: 'Cell text' }), ' L{Escape}');
    expect(screen.queryByRole('textbox', { name: 'Cell text' })).toBeNull();
    expect((store.item(itemId(1))?.d['cells'] as string[][])[2]?.[1]).toBe('Sofia');
  });

  it('does not write when the text did not change', async () => {
    const { store, ui, item } = tableUi();
    render(
      <BoardUiContext value={ui}>
        <Table {...view({ item })} />
      </BoardUiContext>,
    );
    fireEvent.doubleClick(screen.getByText('Maya'));
    await userEvent.keyboard('{Enter}');
    expect(store.canUndo).toBe(false);
  });

  it('does not open a cell for a read-only person, a locked table or a view without a board', () => {
    const viewer = tableUi([TABLE], true);
    const first = render(
      <BoardUiContext value={viewer.ui}>
        <Table {...view({ item: viewer.item })} />
      </BoardUiContext>,
    );
    fireEvent.doubleClick(screen.getByText('Maya'));
    expect(screen.queryByRole('textbox', { name: 'Cell text' })).toBeNull();
    first.unmount();
    const locked = tableUi([{ ...TABLE, lock: true }]);
    const second = render(
      <BoardUiContext value={locked.ui}>
        <Table {...view({ item: locked.item })} />
      </BoardUiContext>,
    );
    fireEvent.doubleClick(screen.getByText('Maya'));
    expect(screen.queryByRole('textbox', { name: 'Cell text' })).toBeNull();
    second.unmount();
    render(<Table {...view({ item: boardItem({ t: 'table', d: { cells: CELLS } }) })} />);
    fireEvent.doubleClick(screen.getByText('Maya'));
    expect(screen.queryByRole('textbox', { name: 'Cell text' })).toBeNull();
  });

  it('tells the person when the table text limit refuses a cell', async () => {
    const notify = vi.fn();
    const store = makeBoardStore([
      {
        ...TABLE,
        d: { cells: [Array.from({ length: 16 }, () => 'x'.repeat(500)), ['']] },
      },
    ]);
    const ui = fakeUi(store, { notify });
    const item = store.item(itemId(1));
    if (!item) throw new Error('no item');
    render(
      <BoardUiContext value={ui}>
        <Table {...view({ item })} />
      </BoardUiContext>,
    );
    // 8000 characters are in the first row already: one more does not fit.
    const cells = screen.getAllByRole('gridcell');
    fireEvent.doubleClick(cells[cells.length - 1] ?? document.body);
    await userEvent.type(screen.getByRole('textbox', { name: 'Cell text' }), 'more{Enter}');
    expect(notify).toHaveBeenCalledWith(
      'Could not save the cell',
      'The table text limit is reached.',
    );
  });
});

describe('the embed card view (BD7a, ADR-0057)', () => {
  it('shows the host only for a card without a preview, as the mockup does', () => {
    const item = boardItem({ t: 'embed', d: { url: 'https://docs.example/guides/rollout' } });
    const { container } = render(<Embed {...view({ item })} />);
    const el = container.querySelector('.bi.bi-embed');
    expect(el?.classList.contains('hostonly')).toBe(true);
    expect(el?.querySelector('.bi-ct')?.textContent).toBe('docs.example');
    expect(el?.querySelector('.bi-host span')?.textContent).toBe(
      'https://docs.example/guides/rollout',
    );
    expect(el?.querySelector('.bi-site')).toBeNull();
  });

  it('shows the site, title and description once a preview is stored', () => {
    const item = boardItem({
      t: 'embed',
      d: {
        url: 'https://docs.example/guides/rollout',
        title: 'Rollout checklist',
        description: 'Staging, flags and the order of a safe release.',
        site: 'Example Docs',
      },
    });
    const { container } = render(<Embed {...view({ item })} />);
    const el = container.querySelector('.bi-embed');
    expect(el?.classList.contains('hostonly')).toBe(false);
    expect(el?.querySelector('.bi-site')?.textContent).toBe('Example Docs');
    expect(el?.querySelector('.bi-ct')?.textContent).toBe('Rollout checklist');
    expect(el?.querySelector('.bi-desc')?.textContent).toBe(
      'Staging, flags and the order of a safe release.',
    );
    expect(el?.querySelector('.bi-host span')?.textContent).toBe('docs.example');
  });

  it('shows the host and says so when the preview is unavailable', () => {
    const store = makeBoardStore([
      { n: 1, t: 'embed', x: 0, y: 0, d: { url: 'https://intranet.example/private' } },
    ]);
    const ui = fakeUi(store);
    const item = store.item(itemId(1));
    if (!item) throw new Error('no item');
    render(
      <BoardUiContext value={ui}>
        <Embed {...view({ item })} />
      </BoardUiContext>,
    );
    expect(screen.queryByText('Preview unavailable')).toBeNull();
    act(() => {
      ui.embedStatus.set(new Map<string, EmbedStatus>([[itemId(1), 'unavailable']]));
    });
    expect(screen.getByText('Preview unavailable')).toBeInTheDocument();
    expect(screen.getByText('intranet.example')).toBeInTheDocument();
  });

  it('never asks for a preview while rendering, whether an agent made the card or not', () => {
    const linkPreview = vi.fn();
    const store = makeBoardStore([
      { n: 1, t: 'embed', x: 0, y: 0, d: { url: 'https://docs.example/a' } },
      {
        n: 2,
        t: 'embed',
        x: 400,
        y: 0,
        d: { url: 'https://docs.example/b', title: 'Stored by a person' },
      },
    ]);
    const ui = fakeUi(store, { linkPreview });
    const fetchSpy = vi.spyOn(globalThis, 'fetch');
    const { container, rerender } = render(<ItemLayer ui={ui} ids={[itemId(1), itemId(2)]} />);
    expect(container.querySelectorAll('.bi-embed')).toHaveLength(2);
    rerender(<ItemLayer ui={ui} ids={[itemId(2), itemId(1)]} />);
    expect(linkPreview).not.toHaveBeenCalled();
    expect(fetchSpy).not.toHaveBeenCalled();
    fetchSpy.mockRestore();
  });

  it('renders a card whose link is not http or https as a plain card, with no link', () => {
    const item = boardItem({ t: 'embed', d: { url: 'javascript:alert(1)' } });
    const { container } = render(<Embed {...view({ item })} />);
    expect(container.querySelector('a')).toBeNull();
    expect(container.querySelector('.bi-ct')?.textContent).toBe('Embed');
  });
});

describe('the file card view (BD7a)', () => {
  const file = boardItem({
    t: 'file',
    d: { file: 'file-1', name: 'onboarding-research.pdf', size: 1843200, mime: 'application/pdf' },
  });

  it('shows the name, kind and size, as the mockup does', () => {
    const { container } = render(<FileCard {...view({ item: file })} />);
    const el = container.querySelector('.bi.bi-file');
    expect(el?.querySelector('.bi-ct')?.textContent).toBe('onboarding-research.pdf');
    expect(el?.querySelector('.bi-desc')?.textContent).toBe('PDF · 1.8 MB');
  });

  it('downloads through the files service only, in a new tab', () => {
    render(<FileCard {...view({ item: file })} />);
    const link = screen.getByRole('link', { name: 'Download onboarding-research.pdf' });
    expect(link).toHaveAttribute('href', '/api/v1/files/file-1/content');
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', expect.stringContaining('noopener'));
    expect(link).toHaveAttribute('data-bd-ui');
  });

  it('falls back to File without a name or type, and offers no link without a file id', () => {
    const bare = boardItem({ t: 'file', d: {} });
    const { container } = render(<FileCard {...view({ item: bare })} />);
    expect(container.querySelector('.bi-ct')?.textContent).toBe('File');
    expect(container.querySelector('.bi-desc')?.textContent).toBe('FILE');
    expect(container.querySelector('a')).toBeNull();
  });

  it('names the kind from the media type', () => {
    expect(fileKindLabel('application/pdf')).toBe('PDF');
    expect(fileKindLabel('image/svg+xml')).toBe('SVG');
    expect(fileKindLabel('text/csv; charset=utf-8')).toBe('CSV');
    expect(fileKindLabel('application/vnd.ms-excel')).toBe('EXCEL');
    expect(fileKindLabel('application/octet-stream')).toBe('FILE');
    expect(fileKindLabel('')).toBe('FILE');
    expect(fileKindLabel('weird')).toBe('FILE');
  });
});

describe('the more shapes (BD7a)', () => {
  it.each(['hexagon', 'star', 'cylinder', 'arrow', 'callout', 'process', 'document'])(
    'draws %s as an SVG outline stretched with the box',
    (shape) => {
      const { container } = render(
        <Shape {...view({ item: boardItem({ t: 'shape', s: { shape }, text: 'Hi' }) })} />,
      );
      const el = container.querySelector('.bi.bi-shape');
      expect(el?.classList.contains(`sh-${shape}`)).toBe(true);
      const svg = el?.querySelector('svg.bi-shs');
      expect(svg?.getAttribute('preserveAspectRatio')).toBe('none');
      expect(svg?.getAttribute('viewBox')).toBe('0 0 100 100');
      expect(svg?.querySelector('polygon, path, rect')).not.toBeNull();
      expect(el?.querySelector('.bi-tx')?.textContent).toBe('Hi');
    },
  );

  it('paints the outline with the item fill and border', () => {
    const { container } = render(
      <Shape
        {...view({
          item: boardItem({ t: 'shape', s: { shape: 'star', fill: 'light_blue', stroke: 'ink' } }),
        })}
      />,
    );
    const star = container.querySelector('svg.bi-shs polygon');
    expect(star?.getAttribute('fill')).not.toBe('var(--surface)');
    expect(star?.getAttribute('stroke')).toBe('var(--fg)');
  });
});

describe('the tag filter on the canvas (BD7a)', () => {
  function board() {
    return makeBoardStore([
      { n: 1, t: 'sticky', x: 0, y: 0, d: { tags: ['Design'] }, text: 'a' },
      { n: 2, t: 'sticky', x: 200, y: 0, d: { tags: ['ship'] }, text: 'b' },
      { n: 3, t: 'sticky', x: 400, y: 0, text: 'c' },
    ]);
  }

  it('dims the items that carry none of the chosen tags, in the DOM', () => {
    const ui = fakeUi(board());
    const { container } = render(<ItemLayer ui={ui} ids={[itemId(1), itemId(2), itemId(3)]} />);
    expect(container.querySelectorAll('[data-dim="true"]')).toHaveLength(0);
    act(() => {
      ui.setTagFilter(['design']);
    });
    const dim = (n: number): string | undefined =>
      container.querySelector<HTMLElement>(`[data-bi="${itemId(n)}"]`)?.dataset['dim'];
    expect(dim(1)).toBeUndefined();
    expect(dim(2)).toBe('true');
    expect(dim(3)).toBe('true');
    expect(container.querySelector(`[data-bi="${itemId(2)}"]`)?.classList.contains('dim')).toBe(
      true,
    );
    act(() => {
      ui.setTagFilter(['design', 'SHIP']);
    });
    expect(dim(2)).toBeUndefined();
    expect(dim(3)).toBe('true');
    act(() => {
      ui.setTagFilter([]);
    });
    expect(container.querySelectorAll('[data-dim="true"]')).toHaveLength(0);
  });

  it('shows the tags of a sticky at its foot', () => {
    const ui = fakeUi(board());
    const { container } = render(<ItemLayer ui={ui} ids={[itemId(1), itemId(3)]} />);
    const first = container.querySelector(`[data-bi="${itemId(1)}"]`);
    expect(first?.querySelector('[data-slot="item-tags"]')?.textContent).toBe('Design');
    const third = container.querySelector(`[data-bi="${itemId(3)}"]`);
    expect(third?.querySelector('[data-slot="item-tags"]')).toBeNull();
  });
});
