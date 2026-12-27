import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { useRef } from 'react';
import { afterEach, describe, expect, it } from 'vitest';
import { useVirtualRows } from './virtual-rows';

function Rows({
  count,
  activeIndex,
  measure = false,
  scrollMargin = 0,
  pinned,
  keyed = false,
}: {
  count: number;
  activeIndex?: number;
  measure?: boolean;
  scrollMargin?: number;
  pinned?: readonly number[];
  keyed?: boolean;
}) {
  const scroll = useRef<HTMLDivElement>(null);
  const rows = useVirtualRows({
    count,
    getScrollElement: () => scroll.current,
    estimateSize: () => 32,
    ...(activeIndex === undefined ? {} : { activeIndex }),
    measure,
    overscan: 2,
    scrollMargin,
    ...(pinned ? { pinned } : {}),
    ...(keyed ? { getItemKey: (index: number) => `k${String(index)}` } : {}),
  });
  return (
    <>
      <button
        onClick={() => {
          rows.scrollToIndex(400);
        }}
      >
        Jump
      </button>
      <button
        onClick={() => {
          rows.scrollToIndex(400, { align: 'start' });
        }}
      >
        Jump to start
      </button>
      <output aria-label="Virtual">{String(rows.virtual)}</output>
      <output aria-label="Total size">{rows.totalSize}</output>
      <div data-testid="scroll" ref={scroll} style={{ height: 160, overflow: 'auto' }}>
        <div style={{ height: scrollMargin }} />
        <div style={{ height: rows.totalSize, position: 'relative' }}>
          {rows.items.map((item) => (
            <div
              key={item.key}
              ref={rows.measureElement}
              data-index={item.index}
              data-testid={`row-${String(item.index)}`}
              data-size={item.size}
              data-start={item.start}
              data-key={String(item.key)}
              style={{
                position: 'absolute',
                top: item.start - scrollMargin,
                width: '100%',
                height: measure && item.index === 0 ? 80 : 32,
              }}
            >
              Row {item.index}
            </div>
          ))}
        </div>
      </div>
    </>
  );
}

describe('useVirtualRows @SHL-FR-53 @SHL-FR-32', () => {
  it('renders every row at the 200-row threshold', () => {
    render(<Rows count={200} />);
    expect(screen.getAllByTestId(/^row-/)).toHaveLength(200);
    expect(screen.getByLabelText('Virtual')).toHaveTextContent('false');
    expect(screen.getByLabelText('Total size')).toHaveTextContent('6400');
  });

  it('renders only a window plus overscan with 500 rows', async () => {
    render(<Rows count={500} />);
    await waitFor(() => expect(screen.getByTestId('row-0')).toBeInTheDocument());
    expect(screen.getAllByTestId(/^row-/).length).toBeLessThan(20);
    expect(screen.getByLabelText('Virtual')).toHaveTextContent('true');
    expect(screen.getByLabelText('Total size')).toHaveTextContent('16000');
  });

  it('keeps the active index rendered when scrolled far away', async () => {
    render(<Rows count={500} activeIndex={0} />);
    const scroll = screen.getByTestId('scroll');
    scroll.scrollTop = 12_800;
    fireEvent.scroll(scroll);
    await waitFor(() => expect(screen.getByTestId('row-400')).toBeInTheDocument());
    expect(screen.getByTestId('row-0')).toBeInTheDocument();
    expect(screen.queryByTestId('row-200')).not.toBeInTheDocument();
  });

  it('scrollToIndex brings a row into view', async () => {
    render(<Rows count={500} />);
    fireEvent.click(screen.getByRole('button', { name: 'Jump' }));
    await waitFor(() => {
      const row = screen.getByTestId('row-400').getBoundingClientRect();
      const viewport = screen.getByTestId('scroll').getBoundingClientRect();
      expect(row.top).toBeGreaterThanOrEqual(viewport.top);
      expect(row.bottom).toBeLessThanOrEqual(viewport.bottom);
    });
  });

  it('uses measured row heights and updates subsequent offsets and total size', async () => {
    render(<Rows count={500} measure />);
    await waitFor(() => expect(screen.getByTestId('row-0')).toHaveAttribute('data-size', '80'));
    expect(screen.getByTestId('row-1')).toHaveAttribute('data-start', '80');
    expect(screen.getByLabelText('Total size')).toHaveTextContent('16048');
  });

  it('scrollMargin shifts item starts and keeps the total size of the rows alone', async () => {
    render(<Rows count={500} scrollMargin={100} />);
    await waitFor(() => expect(screen.getByTestId('row-0')).toHaveAttribute('data-start', '100'));
    expect(screen.getByTestId('row-1')).toHaveAttribute('data-start', '132');
    expect(screen.getByLabelText('Total size')).toHaveTextContent('16000');
  });

  it('scrollMargin also offsets the rows of a small list', () => {
    render(<Rows count={3} scrollMargin={100} />);
    expect(screen.getByTestId('row-0')).toHaveAttribute('data-start', '100');
    expect(screen.getByTestId('row-2')).toHaveAttribute('data-start', '164');
  });

  it('accounts for the margin when choosing the window', async () => {
    render(<Rows count={500} scrollMargin={100} />);
    const scroll = screen.getByTestId('scroll');
    // 100 px of header, then row 100 starts at 3200 px of row content.
    scroll.scrollTop = 100 + 3200;
    fireEvent.scroll(scroll);
    await waitFor(() => expect(screen.getByTestId('row-100')).toBeInTheDocument());
    expect(screen.queryByTestId('row-90')).not.toBeInTheDocument();
  });

  it('keeps pinned indexes mounted in addition to the window', async () => {
    render(<Rows count={500} activeIndex={0} pinned={[300, 9999, -1]} />);
    const scroll = screen.getByTestId('scroll');
    scroll.scrollTop = 12_800;
    fireEvent.scroll(scroll);
    await waitFor(() => expect(screen.getByTestId('row-400')).toBeInTheDocument());
    expect(screen.getByTestId('row-0')).toBeInTheDocument();
    expect(screen.getByTestId('row-300')).toBeInTheDocument();
    expect(screen.queryByTestId('row-200')).not.toBeInTheDocument();
    const indexes = screen.getAllByTestId(/^row-/).map((row) => Number(row.dataset.index));
    expect(indexes).toEqual([...indexes].sort((a, b) => a - b));
  });

  it('uses getItemKey for the key, also when every row is rendered', async () => {
    const { unmount } = render(<Rows count={5} keyed />);
    expect(screen.getByTestId('row-3')).toHaveAttribute('data-key', 'k3');
    unmount();
    render(<Rows count={500} keyed />);
    await waitFor(() => expect(screen.getByTestId('row-0')).toHaveAttribute('data-key', 'k0'));
  });

  it('scrollToIndex honours the alignment', async () => {
    render(<Rows count={500} />);
    fireEvent.click(screen.getByRole('button', { name: 'Jump to start' }));
    await waitFor(() => {
      const row = screen.getByTestId('row-400').getBoundingClientRect();
      const viewport = screen.getByTestId('scroll').getBoundingClientRect();
      expect(Math.abs(row.top - viewport.top)).toBeLessThan(2);
    });
  });
});

function WindowRows({ count, margin }: { count: number; margin: number }) {
  const rows = useVirtualRows({
    count,
    scroll: 'window',
    scrollMargin: margin,
    estimateSize: () => 32,
    overscan: 2,
  });
  return (
    <div>
      <button
        onClick={() => {
          rows.scrollToIndex(400, { align: 'start' });
        }}
      >
        Jump
      </button>
      <div style={{ height: margin }} />
      <div style={{ height: rows.totalSize, position: 'relative' }}>
        {rows.items.map((item) => (
          <div
            key={item.key}
            data-testid={`wrow-${String(item.index)}`}
            style={{
              position: 'absolute',
              top: item.start - margin,
              width: '100%',
              height: 32,
            }}
          >
            Row {item.index}
          </div>
        ))}
      </div>
    </div>
  );
}

describe('useVirtualRows in the window scroller', () => {
  afterEach(() => {
    window.scrollTo(0, 0);
  });

  it('mounts a window of a long list, not every row', async () => {
    render(<WindowRows count={1000} margin={120} />);
    await waitFor(() => expect(screen.getByTestId('wrow-0')).toBeInTheDocument());
    const mounted = screen.getAllByTestId(/^wrow-/).length;
    expect(mounted).toBeGreaterThan(5);
    expect(mounted).toBeLessThan(60);
  });

  it('scrollToIndex moves window.scrollY and mounts the row', async () => {
    render(<WindowRows count={1000} margin={120} />);
    expect(window.scrollY).toBe(0);
    fireEvent.click(screen.getByRole('button', { name: 'Jump' }));
    await waitFor(() => expect(screen.getByTestId('wrow-400')).toBeInTheDocument());
    // Row 400 starts at 120 + 400 * 32 px of the document.
    await waitFor(() => {
      expect(Math.abs(window.scrollY - (120 + 400 * 32))).toBeLessThan(40);
    });
  });

  it('follows the document scroll position', async () => {
    render(<WindowRows count={1000} margin={120} />);
    window.scrollTo(0, 120 + 600 * 32);
    fireEvent.scroll(window);
    await waitFor(() => expect(screen.getByTestId('wrow-600')).toBeInTheDocument());
    expect(screen.queryByTestId('wrow-0')).not.toBeInTheDocument();
  });
});
