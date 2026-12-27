import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { PRIORITY_VALUES, PriorityGlyph } from './priority-glyph';

describe('PriorityGlyph', () => {
  it.each(PRIORITY_VALUES)('%s is an image with its accessible name and a title', (priority) => {
    const { container } = render(
      <PriorityGlyph priority={priority} label={`Priority ${priority}`} />,
    );
    const img = screen.getByRole('img', { name: `Priority ${priority}` });
    expect(img.tagName.toLowerCase()).toBe('svg');
    expect(container.querySelector('title')?.textContent).toBe(`Priority ${priority}`);
    expect(img).toHaveAttribute('width', '14');
  });

  it('honours size and className', () => {
    render(<PriorityGlyph priority="urgent" label="Urgent" size={20} className="shrink-0" />);
    const img = screen.getByRole('img', { name: 'Urgent' });
    expect(img).toHaveAttribute('width', '20');
    expect(img).toHaveClass('shrink-0');
  });

  it('draws every priority differently and only from tokens', () => {
    const markup = PRIORITY_VALUES.map((p) => {
      const { container } = render(<PriorityGlyph priority={p} label={p} />);
      return container.innerHTML;
    });
    expect(new Set(markup).size).toBe(PRIORITY_VALUES.length);
    for (const m of markup) expect(m).not.toMatch(/#[0-9a-f]{3,8}\b|rgb|hsl/i);
  });

  it('requires a label', () => {
    // @ts-expect-error label is required
    render(<PriorityGlyph priority="high" />);
  });
});
