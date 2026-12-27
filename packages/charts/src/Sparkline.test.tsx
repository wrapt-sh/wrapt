import { render } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { runAxe } from './test/axe';
import { Sparkline } from './Sparkline';

describe('Sparkline', () => {
  it('is aria-hidden with a 1.5 px line, a 10% fill and an end dot in the slot colour', () => {
    const { container } = render(
      <Sparkline data={[3, 5, 4, 8]} slot={2} width={100} height={30} />,
    );
    const svg = container.querySelector('svg') as SVGElement;
    expect(svg).toHaveAttribute('aria-hidden', 'true');
    const paths = svg.querySelectorAll('path');
    expect(paths).toHaveLength(2);
    expect((paths[1] as SVGElement).style.stroke).toBe('var(--s2)');
    expect((paths[1] as SVGElement).style.strokeWidth).toBe('1.5');
    expect((paths[0] as SVGElement).style.fillOpacity).toBe('0.1');
    const dot = svg.querySelector('circle') as SVGElement;
    expect(dot.getAttribute('r')).toBe('3');
    // the mockup's X(n-1) = 1 + (w - 6), Y(max) = 3
    expect(Number(dot.getAttribute('cx'))).toBeCloseTo(95);
    expect(Number(dot.getAttribute('cy'))).toBeCloseTo(3);
  });

  it('handles empty, flat and single-value data and nulls', () => {
    expect(() => render(<Sparkline data={[]} />)).not.toThrow();
    const flat = render(<Sparkline data={[2, 2, 2]} />);
    expect(flat.container.querySelectorAll('path')).toHaveLength(2);
    const one = render(<Sparkline data={[4]} />);
    expect(one.container.querySelectorAll('circle').length).toBeGreaterThan(0);
    const gap = render(<Sparkline data={[1, null, 3, 4]} />);
    expect(gap.container.querySelectorAll('path')).toHaveLength(1);
  });

  it('passes axe', async () => {
    const { container } = render(<Sparkline data={[1, 2, 3]} />);
    expect(await runAxe(container)).toEqual([]);
  });
});
