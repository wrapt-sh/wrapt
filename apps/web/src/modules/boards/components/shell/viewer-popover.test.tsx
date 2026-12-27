import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import axe from 'axe-core';
import { Awareness } from 'y-protocols/awareness';
import { describe, expect, it, vi } from 'vitest';
import { BoardUi } from '../../canvas/board-ui';
import { fakeSession, makeBoardStore } from '../../canvas/test-support';

vi.mock('../../presence/history-api', () => ({
  viewerHistoryQuery: (ref: string, range: string) => ({
    queryKey: ['viewers', ref, range],
    queryFn: () =>
      Promise.resolve({
        range,
        step_seconds: 3600,
        items: [
          { at: '2026-10-31T10:00:00Z', peak_viewers: 5, peak_editors: 2 },
          { at: '2026-10-31T11:00:00Z', peak_viewers: 3, peak_editors: 1 },
        ],
      }),
  }),
}));

const { PresenceAvatars } = await import('./PresenceAvatars');

function setup() {
  const store = makeBoardStore([{ n: 1, x: 0, y: 0, w: 100, h: 100 }]);
  const awareness = new Awareness(store.doc);
  awareness.setLocalStateField('user', {
    id: '0192f3a0-0000-7000-8000-000000000001',
    name: 'Maya Lind',
  });
  const ui = new BoardUi({ ...fakeSession(store), awareness }, {}, false);
  ui.setReadOnly(false);
  return ui;
}

describe('the viewer history popover (BD7c1 C2)', () => {
  it('opens from the chevron beside the avatars, summarises counts and passes axe', async () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    render(
      <QueryClientProvider client={client}>
        <PresenceAvatars ui={setup()} boardKey="B-7" />
      </QueryClientProvider>,
    );
    expect(screen.queryByText('Viewers')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Viewer history' }));
    expect(
      await screen.findByRole('img', { name: 'Peak 5 viewers, 2 editors in the last day' }),
    ).toBeTruthy();
    const results = await axe.run(document.body, {
      rules: { 'color-contrast': { enabled: false } },
    });
    expect(
      results.violations.filter((v) => v.impact === 'critical' || v.impact === 'serious'),
    ).toEqual([]);
  });

  it('has no chevron when no board key is given', () => {
    render(<PresenceAvatars ui={setup()} />);
    expect(screen.queryByRole('button', { name: 'Viewer history' })).toBeNull();
  });
});
