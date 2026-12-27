import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import type { SearchItem } from '@/shell/sdk';
import LoopSearchRow from './search';

const item = (extra: Partial<SearchItem> = {}): SearchItem => ({
  ref: 'L-3',
  kind: 'loop',
  title: 'Weekly product digest',
  subtitle: 'Mondays at 11:00',
  highlights: { title: [[7, 14]], snippet: [] },
  chip: { status: 'active' },
  ...extra,
});
afterEach(cleanup);

describe('the loop search row (AG7b F1)', () => {
  it('shows the glyph, the highlighted name, the status, the subtitle and the key', () => {
    const { container } = render(<LoopSearchRow item={item()} />);
    expect([...container.querySelectorAll('mark')].map((m) => m.textContent)).toEqual(['product']);
    expect(container.querySelector('[data-status="active"]')).not.toBeNull();
    expect(screen.getByText('Active')).toBeTruthy();
    expect(screen.getByText('Mondays at 11:00')).toBeTruthy();
    expect(screen.getByText('L-3')).toBeTruthy();
    expect(container.textContent).toContain('Weekly product digest');
  });

  it('labels a paused and a draft loop', () => {
    const { unmount } = render(<LoopSearchRow item={item({ chip: { status: 'paused' } })} />);
    expect(screen.getByText('Paused')).toBeTruthy();
    unmount();
    render(<LoopSearchRow item={item({ chip: { status: 'draft' } })} />);
    expect(screen.getByText('Draft')).toBeTruthy();
  });

  it('copes with no status and no subtitle', () => {
    const bare = item({ chip: { status: null } });
    delete bare.subtitle;
    const { container } = render(<LoopSearchRow item={bare} />);
    expect(container.textContent).toContain('Weekly product digest');
    expect(screen.queryByText('Active')).toBeNull();
  });
});
