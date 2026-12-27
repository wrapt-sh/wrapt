import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { STATUS_VALUES, StatusGlyph } from './status-glyph';

describe('StatusGlyph', () => {
  it('supports suggested and canceled with distinct labelled geometry (A3)', () => {
    expect(STATUS_VALUES).toContain('suggested');
    expect(STATUS_VALUES).toContain('canceled');
    const { container } = render(
      <>
        <StatusGlyph status="suggested" label="Suggested" />
        <StatusGlyph status="canceled" label="Canceled" />
      </>,
    );
    expect(screen.getByRole('img', { name: 'Suggested' })).toBeInTheDocument();
    expect(screen.getByRole('img', { name: 'Canceled' })).toBeInTheDocument();
    expect(container.querySelector('[aria-label="Suggested"] circle')).toHaveAttribute(
      'stroke-dasharray',
    );
    expect(container.querySelector('[aria-label="Canceled"] path')).not.toBeNull();
  });
  it.each(STATUS_VALUES)('%s is an image with its accessible name and a title', (status) => {
    const { container } = render(<StatusGlyph status={status} label={`Status ${status}`} />);
    const img = screen.getByRole('img', { name: `Status ${status}` });
    expect(img.tagName.toLowerCase()).toBe('svg');
    expect(container.querySelector('title')?.textContent).toBe(`Status ${status}`);
    expect(img).toHaveAttribute('width', '14');
  });

  it('honours size and className', () => {
    render(<StatusGlyph status="done" label="Done" size={20} className="shrink-0" />);
    const img = screen.getByRole('img', { name: 'Done' });
    expect(img).toHaveAttribute('width', '20');
    expect(img).toHaveAttribute('height', '20');
    expect(img).toHaveClass('shrink-0');
  });

  it('draws every status differently and only from tokens', () => {
    const markup = STATUS_VALUES.map((s) => {
      const { container } = render(<StatusGlyph status={s} label={s} />);
      return container.innerHTML;
    });
    expect(new Set(markup).size).toBe(STATUS_VALUES.length);
    for (const m of markup) expect(m).not.toMatch(/#[0-9a-f]{3,8}\b|rgb|hsl/i);
  });

  it('requires a label', () => {
    // @ts-expect-error label is required
    render(<StatusGlyph status="done" />);
  });
});
