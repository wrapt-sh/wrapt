import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import type { SearchItem } from '@/shell/sdk';
import NoteSearchRow from './search';

const item = (extra: Partial<SearchItem> = {}): SearchItem => ({
  ref: 'N-4',
  kind: 'note',
  title: 'Pricing page copy',
  highlights: { title: [[0, 7]], snippet: [] },
  chip: { status: null },
  ...extra,
});
afterEach(cleanup);

describe('the note search row (WK2b D7)', () => {
  it('highlights the title and shows the key', () => {
    const { container } = render(<NoteSearchRow item={item()} />);
    expect([...container.querySelectorAll('mark')].map((m) => m.textContent)).toEqual(['Pricing']);
    expect(screen.getByText('N-4')).toBeTruthy();
    expect(container.textContent).toContain('Pricing page copy');
  });

  it('shows the snippet with its highlights', () => {
    const { container } = render(
      <NoteSearchRow
        item={item({
          snippet: 'Charge per seat, billed yearly',
          highlights: { title: [], snippet: [[11, 15]] },
        })}
      />,
    );
    expect(container.textContent).toContain('Charge per seat, billed yearly');
    expect([...container.querySelectorAll('mark')].map((m) => m.textContent)).toEqual(['seat']);
  });

  it('shows the section heading when the hit is a section', () => {
    render(<NoteSearchRow item={item({ subtitle: 'Annual plans', anchor: '7f3a9c2b1e' })} />);
    expect(screen.getByText('Annual plans')).toBeTruthy();
  });

  it('shows no section line for a page-level hit', () => {
    const { container } = render(<NoteSearchRow item={item()} />);
    expect(container.querySelectorAll('[data-slot="section"]')).toHaveLength(0);
  });
});
