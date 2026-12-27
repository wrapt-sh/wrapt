import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, describe, expect, it } from 'vitest';
import type { SearchItem } from '@/shell/sdk';
import ThreadSearchRow from './search';

const item = (chip: SearchItem['chip'] = { status: 'running' }): SearchItem => ({
  ref: 'TH-1',
  kind: 'thread',
  title: 'Quality Check: failing tests',
  subtitle: 'Claude Code',
  highlights: { title: [[0, 7]], snippet: [] },
  chip,
});
afterEach(cleanup);

describe('the thread search row', () => {
  it('shows the glyph, title, key, status pill and agent', () => {
    const { container } = render(<ThreadSearchRow item={item()} />);
    expect(screen.getByRole('img', { name: 'Working' })).toBeTruthy();
    expect(container.textContent).toContain('Quality Check: failing tests');
    expect(screen.getByText('TH-1')).toBeTruthy();
    expect(screen.getByText('Working', { selector: 'span' })).toBeTruthy();
    expect(screen.getByText('Claude Code')).toBeTruthy();
    expect([...container.querySelectorAll('mark')].map((m) => m.textContent)).toEqual(['Quality']);
  });

  it('works without a status or an agent', () => {
    render(<ThreadSearchRow item={{ ...item({ status: null }), subtitle: undefined as never }} />);
    expect(screen.getByText('TH-1')).toBeTruthy();
  });
});
