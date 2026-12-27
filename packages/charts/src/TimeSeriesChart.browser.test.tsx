import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { activation, pct } from './fixtures';
import { TimeSeriesChart } from './TimeSeriesChart';

describe('TimeSeriesChart in a real browser', () => {
  it('fills its container and follows it when it resizes', async () => {
    const { container } = render(
      <div id="host" style={{ width: 500 }}>
        <TimeSeriesChart title="Activation rate" series={[activation()]} grain="week" />
      </div>,
    );
    const svg = () => container.querySelector('svg[width]');
    await waitFor(() => {
      expect(svg()?.getAttribute('width')).toBe('500');
    });
    (container.querySelector('#host') as HTMLElement).style.width = '320px';
    await waitFor(() => {
      expect(svg()?.getAttribute('width')).toBe('320');
    });
  });

  it('snaps the crosshair to the nearest x under the pointer', async () => {
    const { container } = render(
      <div style={{ width: 600 }}>
        <TimeSeriesChart
          title="Activation rate"
          series={[activation()]}
          grain="week"
          yFormat={pct}
          yAxisFormat={pct}
          y={{ min: 20 }}
        />
      </div>,
    );
    await waitFor(() => {
      expect(container.querySelector('svg')?.getAttribute('width')).toBe('600');
    });
    const svg = container.querySelector('svg') as SVGSVGElement;
    const r = svg.getBoundingClientRect();
    // 11 gaps over x 44..586: point 5 sits at 44 + 542 * 5 / 11; the pointer is 6 px off it.
    const x = 44 + (542 * 5) / 11 + 6;
    fireEvent.pointerMove(screen.getByRole('group', { name: /chart\. Use/ }), {
      clientX: r.left + x,
      clientY: r.top + 100,
    });
    await waitFor(() => {
      expect(container.querySelector('[data-tooltip]')?.textContent).toContain('Week of Aug 31');
    });
    expect(Number(container.querySelector('[data-crosshair]')?.getAttribute('x1'))).toBeCloseTo(
      44 + (542 * 5) / 11,
      1,
    );
    fireEvent.pointerMove(screen.getByRole('group', { name: /chart\. Use/ }), {
      clientX: r.left + 10,
      clientY: r.top + 100,
    });
    await waitFor(() => {
      expect(container.querySelector('[data-tooltip]')).toBeNull();
    });
  });
});
