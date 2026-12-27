import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { Logo } from './logo';

describe('Logo', () => {
  it('is decorative without a label', () => {
    const { container } = render(<Logo />);
    const svg = container.querySelector('svg');
    expect(svg).toHaveAttribute('aria-hidden', 'true');
    expect(screen.queryByRole('img')).toBeNull();
  });

  it('is a named image with a label', () => {
    render(<Logo label="Wrapt" />);
    expect(screen.getByRole('img', { name: 'Wrapt' })).toBeInTheDocument();
  });

  it('draws the Ribbon W: a dark tile, two ribbon strokes and two white runs, from tokens', () => {
    const { container } = render(<Logo />);
    const strokes = [...container.querySelectorAll('path')].map((p) => p.style.stroke);
    expect(strokes).toEqual([
      'var(--logo-fold)',
      'var(--logo-fold)',
      'var(--logo-face)',
      'var(--logo-face)',
    ]);
    expect(container.querySelector('rect')).toHaveStyle({ fill: 'var(--logo-ground)' });
  });

  it('has an edge that follows the --logo-edge token (light only on dark grounds)', () => {
    const { container } = render(<Logo />);
    const edge = container.querySelector('[data-part="edge"]');
    expect(edge).toHaveStyle({ stroke: 'var(--logo-edge)' });
  });
});
