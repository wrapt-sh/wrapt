import { render, screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import type { SearchItem } from '@/shell/sdk';
import MeetingSearchRow from './search';

const base: SearchItem = {
  ref: 'M-41',
  kind: 'meeting',
  title: 'Growth sync',
  highlights: { title: [], snippet: [] },
  chip: { status: null },
};

describe('meeting search row (CC2b G8.1)', () => {
  it('shows the title, the key and the subtitle of a title hit', () => {
    render(
      <MeetingSearchRow
        item={{
          ...base,
          subtitle: 'Oct 20 · Google Meet',
          highlights: { title: [[0, 6]], snippet: [] },
        }}
      />,
    );
    expect(screen.getByText('Growth')).toContainHTML('Growth');
    expect(screen.getByText('M-41')).toBeInTheDocument();
    expect(screen.getByText('Oct 20 · Google Meet')).toBeInTheDocument();
    expect(document.querySelector('mark')?.textContent).toBe('Growth');
  });

  it('shows the moment, the speaker and the line of a transcript hit', () => {
    render(
      <MeetingSearchRow
        item={{
          ...base,
          anchor: 'M-41@00:01:40',
          subtitle: 'Maya Lind',
          snippet: 'Then we do not call it early.',
          highlights: { title: [], snippet: [[15, 19]] },
        }}
      />,
    );
    expect(screen.getByText('01:40')).toBeInTheDocument();
    expect(screen.getByText(/Maya Lind/)).toBeInTheDocument();
    expect(document.querySelector('mark')?.textContent).toBe('call');
  });
});
