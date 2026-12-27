import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach, describe, expect, it } from 'vitest';
import { TableSpacer } from './TableSpacer';
import { resolveTableScroller, useTableWindow } from './use-table-window';

const ROW = 32;

function Rows({
  count,
  activeIndex,
  pinned,
  wide = false,
}: {
  count: number;
  activeIndex?: number;
  pinned?: readonly number[];
  wide?: boolean;
}) {
  const win = useTableWindow({
    count,
    estimateSize: ROW,
    overscan: 2,
    ...(activeIndex === undefined ? {} : { activeIndex }),
    ...(pinned ? { pinned } : {}),
    getItemKey: (index) => `r${String(index)}`,
  });
  return (
    <table
      {...win.tableProps()}
      style={{ borderCollapse: 'collapse', width: '100%' }}
      aria-label="Fixture"
    >
      <thead>
        <tr>
          <th style={{ textAlign: 'left' }}>Name</th>
          <th style={{ textAlign: 'left' }}>Notes</th>
        </tr>
      </thead>
      <tbody>
        {win.entries.map((entry) =>
          entry.kind === 'spacer' ? (
            <TableSpacer key={entry.key} height={entry.height} colSpan={2} />
          ) : (
            <tr
              key={entry.key}
              {...win.rowProps(entry.index)}
              data-testid={`row-${String(entry.index)}`}
              style={{ height: ROW, boxSizing: 'border-box' }}
            >
              <td style={{ padding: 0 }}>Row {entry.index}</td>
              <td style={{ padding: 0 }}>
                {wide && entry.index % 2 === 0
                  ? 'A much longer note than the others '.repeat(3)
                  : 'x'}
              </td>
            </tr>
          ),
        )}
      </tbody>
    </table>
  );
}

function Region({ children }: { children: ReactNode }) {
  return (
    <div data-testid="region" style={{ height: 300, overflow: 'auto' }}>
      <div style={{ height: 80 }}>Page header above the table</div>
      {children}
    </div>
  );
}

const mountedRows = () => document.querySelectorAll('tr[data-index]');

afterEach(() => {
  window.scrollTo(0, 0);
});

describe('useTableWindow in a scroll region', () => {
  it('mounts a window of 1,000 rows and reports the whole table to assistive tech', async () => {
    render(
      <Region>
        <Rows count={1000} />
      </Region>,
    );
    await waitFor(() => expect(screen.getByTestId('row-0')).toBeInTheDocument());
    expect(mountedRows().length).toBeLessThan(40);
    const table = screen.getByRole('table', { name: 'Fixture' });
    expect(table).toHaveAttribute('aria-rowcount', '1001');
    expect(screen.getByTestId('row-0')).toHaveAttribute('aria-rowindex', '2');
    expect(screen.getByTestId('row-0')).toHaveAttribute('data-index', '0');
    expect(table.querySelector('[data-table-spacer]')).not.toBeNull();
  });

  it('mounts every row at 200 rows, with no spacers and no measure attributes', () => {
    render(
      <Region>
        <Rows count={200} />
      </Region>,
    );
    expect(screen.getAllByTestId(/^row-/)).toHaveLength(200);
    const table = screen.getByRole('table', { name: 'Fixture' });
    expect(table.querySelector('[data-table-spacer]')).toBeNull();
    expect(table.querySelector('[data-index]')).toBeNull();
    expect(table).toHaveAttribute('aria-rowcount', '201');
    expect(screen.getByTestId('row-199')).toHaveAttribute('aria-rowindex', '201');
    expect(table.style.tableLayout).toBe('');
  });

  it('keeps the active row mounted after scrolling away', async () => {
    render(
      <Region>
        <Rows count={1000} activeIndex={3} />
      </Region>,
    );
    const region = screen.getByTestId('region');
    region.scrollTop = 500 * ROW;
    fireEvent.scroll(region);
    await waitFor(() => expect(screen.getByTestId('row-500')).toBeInTheDocument());
    expect(screen.getByTestId('row-3')).toBeInTheDocument();
    expect(screen.queryByTestId('row-250')).not.toBeInTheDocument();
  });

  it('lays out a non-contiguous range exactly: spacers plus rows equal the total, each row at its start', async () => {
    render(
      <Region>
        <Rows count={1000} pinned={[0]} />
      </Region>,
    );
    const region = screen.getByTestId('region');
    region.scrollTop = 400 * ROW;
    fireEvent.scroll(region);
    await waitFor(() => expect(screen.getByTestId('row-400')).toBeInTheDocument());
    expect(screen.getByTestId('row-0')).toBeInTheDocument();
    const table = screen.getByRole('table', { name: 'Fixture' });
    const body = table.querySelector('tbody');
    if (!body) throw new Error('no tbody');
    const spacers = Array.from(body.querySelectorAll('[data-table-spacer]'));
    // Rows 0 and the window around 400 are separated by an omitted interval.
    expect(spacers.length).toBeGreaterThanOrEqual(2);
    const rows = Array.from(body.querySelectorAll<HTMLElement>('tr[data-index]'));
    const spacerHeight = spacers.reduce((sum, row) => sum + row.getBoundingClientRect().height, 0);
    const rowHeight = rows.reduce((sum, row) => sum + row.getBoundingClientRect().height, 0);
    expect(Math.round(spacerHeight + rowHeight)).toBe(1000 * ROW);
    const bodyTop = body.getBoundingClientRect().top;
    for (const row of rows) {
      const index = Number(row.dataset.index);
      expect(Math.round(row.getBoundingClientRect().top - bodyTop)).toBe(index * ROW);
    }
  });

  it('freezes the column widths above 200 rows and not at or below it', async () => {
    const { unmount } = render(
      <Region>
        <Rows count={150} wide />
      </Region>,
    );
    const small = screen.getByRole('table', { name: 'Fixture' });
    expect(small.style.tableLayout).toBe('');
    expect(small.querySelector('th')?.style.width).toBe('');
    unmount();
    render(
      <Region>
        <Rows count={600} wide />
      </Region>,
    );
    const table = screen.getByRole('table', { name: 'Fixture' });
    await waitFor(() => {
      expect(table.style.tableLayout).toBe('fixed');
    });
    const headers = Array.from(table.querySelectorAll('th'));
    const before = headers.map((cell) => cell.getBoundingClientRect().width);
    for (const cell of headers) expect(cell.style.width).toMatch(/px$/);
    const region = screen.getByTestId('region');
    region.scrollTop = 300 * ROW;
    fireEvent.scroll(region);
    await waitFor(() => expect(screen.getByTestId('row-300')).toBeInTheDocument());
    expect(headers.map((cell) => cell.getBoundingClientRect().width)).toEqual(before);
  });

  it('recaptures the widths when the table width changes', async () => {
    render(
      <Region>
        <div data-testid="holder" style={{ width: 600 }}>
          <Rows count={400} />
        </div>
      </Region>,
    );
    const table = screen.getByRole('table', { name: 'Fixture' });
    await waitFor(() => {
      expect(table.style.tableLayout).toBe('fixed');
    });
    const first = table.querySelector('th')?.getBoundingClientRect().width ?? 0;
    screen.getByTestId('holder').style.width = '1000px';
    await waitFor(() => {
      expect(table.querySelector('th')?.getBoundingClientRect().width ?? 0).toBeGreaterThan(first);
    });
  });

  it('goes back to the natural layout when the list shrinks to 200 rows', async () => {
    const view = render(
      <Region>
        <Rows count={300} />
      </Region>,
    );
    const table = screen.getByRole('table', { name: 'Fixture' });
    await waitFor(() => {
      expect(table.style.tableLayout).toBe('fixed');
    });
    view.rerender(
      <Region>
        <Rows count={200} />
      </Region>,
    );
    await waitFor(() => {
      expect(table.style.tableLayout).toBe('');
    });
    expect(table.querySelector('th')?.style.width).toBe('');
  });
});

describe('useTableWindow in the document scroller', () => {
  it('measures the content above the table and follows the window scroll', async () => {
    render(
      <>
        <div style={{ height: 240 }}>Header and filters</div>
        <Rows count={1000} />
      </>,
    );
    await waitFor(() => expect(screen.getByTestId('row-0')).toBeInTheDocument());
    window.scrollTo(0, 240 + 500 * ROW);
    fireEvent.scroll(window);
    await waitFor(() => expect(screen.getByTestId('row-500')).toBeInTheDocument());
    expect(screen.queryByTestId('row-0')).not.toBeInTheDocument();
    expect(mountedRows().length).toBeLessThan(60);
  });
});

describe('resolveTableScroller', () => {
  function tableIn(wrapper: (child: HTMLElement) => HTMLElement): HTMLElement {
    const table = document.createElement('table');
    const root = wrapper(table);
    document.body.append(root);
    return table;
  }
  const wrap = (style: Partial<CSSStyleDeclaration>, attr?: string) => (child: HTMLElement) => {
    const div = document.createElement('div');
    Object.assign(div.style, style);
    if (attr) div.setAttribute(attr, '');
    div.append(child);
    return div;
  };

  afterEach(() => {
    document.body.replaceChildren();
  });

  it('is the document when nothing scrolls', () => {
    expect(resolveTableScroller(tableIn(wrap({})))).toBeNull();
  });

  it('does not take a Panel wrapper whose overflow-x makes overflow-y auto', () => {
    const table = tableIn(wrap({ overflowX: 'auto' }));
    expect(getComputedStyle(table.parentElement as HTMLElement).overflowY).toBe('auto');
    expect(resolveTableScroller(table)).toBeNull();
  });

  it('takes a height-limited ancestor marked data-page-scroll', () => {
    const table = tableIn(wrap({ overflowY: 'auto', height: '300px' }, 'data-page-scroll'));
    expect(resolveTableScroller(table)).toBe(table.parentElement);
  });

  it('skips a data-page-scroll element that grows with its content (phone) and takes main#main', () => {
    const main = document.createElement('main');
    main.id = 'main';
    main.style.overflowY = 'auto';
    main.style.height = '300px';
    const pane = document.createElement('div');
    pane.setAttribute('data-page-scroll', '');
    pane.style.overflowY = 'auto';
    const table = document.createElement('table');
    pane.append(table);
    main.append(pane);
    document.body.append(main);
    expect(resolveTableScroller(table)).toBe(main);
  });

  it('skips a data-page-scroll element that does not scroll at all and uses the document', () => {
    const table = tableIn(wrap({ overflowY: 'auto' }, 'data-page-scroll'));
    expect(resolveTableScroller(table)).toBeNull();
  });

  it('takes a scroll region with a height limit', () => {
    const table = tableIn(wrap({ overflowY: 'auto', maxHeight: '300px' }));
    expect(resolveTableScroller(table)).toBe(table.parentElement);
  });

  it('takes main#main when it scrolls (phone)', () => {
    const main = document.createElement('main');
    main.id = 'main';
    main.style.overflowY = 'auto';
    const table = document.createElement('table');
    main.append(table);
    document.body.append(main);
    expect(resolveTableScroller(table)).toBe(main);
  });
});
