import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { ChartFrame, type ChartTable } from './ChartFrame';

function table(count: number): ChartTable {
  return {
    columns: ['Day', 'Value'],
    rows: Array.from({ length: count }, (_, i) => [`Day ${String(i + 1)}`, String(i * 3)]),
  };
}

function Frame({ count, height }: { count: number; height?: number }) {
  return (
    <ChartFrame title="Signups" table={table(count)} view="table" height={height}>
      <svg />
    </ChartFrame>
  );
}

const bodyRows = (root: HTMLElement) => root.querySelectorAll('tbody > tr:not([aria-hidden])');

describe('ChartFrame table in a real browser', () => {
  it('mounts only a window of 1,000 rows and reports the full count', async () => {
    const { container } = render(<Frame count={1000} height={300} />);
    await waitFor(() => {
      expect(bodyRows(container).length).toBeGreaterThan(0);
    });
    expect(bodyRows(container).length).toBeLessThan(100);
    expect(screen.getByRole('table')).toHaveAttribute('aria-rowcount', '1001');
    expect(bodyRows(container)[0]).toHaveAttribute('aria-rowindex', '2');
    expect(screen.getByRole('region', { name: 'Signups table' })).toHaveAttribute('tabindex', '0');
  });

  it('moves the window when the region scrolls', async () => {
    const { container } = render(<Frame count={1000} height={300} />);
    const region = screen.getByRole('region', { name: 'Signups table' });
    await waitFor(() => {
      expect(bodyRows(container).length).toBeGreaterThan(0);
    });
    region.scrollTop = 20000;
    fireEvent.scroll(region);
    await waitFor(() => {
      expect(screen.queryByText('Day 1', { exact: true })).toBeNull();
    });
    expect(bodyRows(container).length).toBeLessThan(100);
  });

  it('mounts all 200 rows with today markup', () => {
    const { container } = render(<Frame count={200} height={300} />);
    expect(bodyRows(container)).toHaveLength(200);
    expect(screen.getByRole('table')).not.toHaveAttribute('aria-rowcount');
    expect(container.querySelector('tbody > tr[aria-hidden]')).toBeNull();
  });

  it('windows a table without a height against the page scroller', async () => {
    const { container } = render(<Frame count={1000} />);
    await waitFor(() => {
      expect(bodyRows(container).length).toBeGreaterThan(0);
    });
    expect(bodyRows(container).length).toBeLessThan(100);
    expect(screen.getByRole('table')).toHaveAttribute('aria-rowcount', '1001');
  });

  it('ignores a wrapper that only has overflow-x and follows the window', async () => {
    const { container } = render(
      <div style={{ overflowX: 'auto' }}>
        <Frame count={1000} />
      </div>,
    );
    await waitFor(() => {
      expect(bodyRows(container).length).toBeGreaterThan(0);
    });
    expect(bodyRows(container).length).toBeLessThan(100);
    window.scrollTo(0, 5000);
    await waitFor(() => {
      expect(screen.queryByText('Day 1', { exact: true })).toBeNull();
    });
    window.scrollTo(0, 0);
  });
});
