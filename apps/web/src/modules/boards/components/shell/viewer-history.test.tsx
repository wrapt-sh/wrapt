import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import axe from 'axe-core';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { ViewerPoint, ViewerRange } from '../../presence/history-api';

const point = (n: number, viewers: number, editors: number): ViewerPoint => ({
  at: `2026-10-31T${String(10 + n).padStart(2, '0')}:00:00Z`,
  peak_viewers: viewers,
  peak_editors: editors,
});

const calls: string[] = [];
let respond: (range: ViewerRange) => Promise<unknown>;

vi.mock('../../presence/history-api', () => ({
  viewerHistoryQuery: (ref: string, range: ViewerRange) => ({
    queryKey: ['viewers', ref, range],
    queryFn: () => {
      calls.push(`${ref}:${range}`);
      return respond(range);
    },
  }),
}));

const { ViewerHistory, summarize, sparkPoints } = await import('./ViewerHistory');

function mount() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <QueryClientProvider client={client}>
      <ViewerHistory boardKey="B-7" />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  calls.length = 0;
  respond = (range) =>
    Promise.resolve({
      range,
      step_seconds: 3600,
      items: [point(0, 1, 1), point(1, 5, 2), point(2, 3, 1)],
    });
});

describe('the viewer history (BD7c1 C2)', () => {
  it('summarises the peaks as text and draws the points', async () => {
    const view = mount();
    expect(
      await screen.findByRole('img', { name: 'Peak 5 viewers, 2 editors in the last day' }),
    ).toBeTruthy();
    const line = view.container.querySelector('polyline');
    expect(line?.getAttribute('points')?.split(' ')).toHaveLength(3);
    expect(screen.getByText(/Counts only, no names/)).toBeTruthy();
  });

  it('draws a visible line with styles the app has, not mockup-only classes', async () => {
    const view = mount();
    await screen.findByRole('img');
    const line = view.container.querySelector('polyline');
    expect(line?.getAttribute('stroke')).toBe('currentColor');
    expect(Number(line?.getAttribute('stroke-width'))).toBeGreaterThan(0);
    expect(line?.closest('svg')?.getAttribute('class')).toContain('text-accent');
    expect(view.container.innerHTML).not.toMatch(/class="[^"]*\b(bd-|btn\b|seg\b|faint\b)/);
  });

  it('shows an empty state when nobody had the board open', async () => {
    respond = (range) => Promise.resolve({ range, step_seconds: 3600, items: [] });
    mount();
    expect(await screen.findByText(/No one has had this board open in the last day/)).toBeTruthy();
    expect(screen.queryByRole('img')).toBeNull();
  });

  it('switches the range and asks again', async () => {
    mount();
    await screen.findByRole('img');
    await userEvent.click(screen.getByRole('button', { name: 'Week' }));
    expect(screen.getByRole('button', { name: 'Week' }).getAttribute('aria-pressed')).toBe('true');
    expect(await screen.findByRole('img', { name: /in the last week/ })).toBeTruthy();
    expect(calls).toEqual(['B-7:day', 'B-7:week']);
  });

  it('shows loading, then an error with a retry', async () => {
    let fail = true;
    respond = (range) =>
      fail
        ? Promise.reject(new Error('boom'))
        : Promise.resolve({ range, step_seconds: 3600, items: [point(0, 2, 1)] });
    mount();
    expect(screen.getByText(/Loading viewers/)).toBeTruthy();
    expect(await screen.findByRole('alert')).toBeTruthy();
    fail = false;
    await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
    await waitFor(() => {
      expect(
        screen.getByRole('img', { name: 'Peak 2 viewers, 1 editor in the last day' }),
      ).toBeTruthy();
    });
  });

  it('has no axe violations and never shows a name or id', async () => {
    const view = mount();
    await screen.findByRole('img');
    const results = await axe.run(view.container, {
      rules: { 'color-contrast': { enabled: false } },
    });
    expect(
      results.violations.filter((v) => v.impact === 'critical' || v.impact === 'serious'),
    ).toEqual([]);
    expect(view.container.textContent).not.toMatch(/user:|@|-7000-/);
  });
});

describe('summarize and sparkPoints', () => {
  it('uses singular and the max of each count', () => {
    expect(summarize([point(0, 1, 1)], 'month')).toBe('Peak 1 viewer, 1 editor in the last month');
    expect(summarize([point(0, 2, 0), point(1, 4, 3)], 'week')).toBe(
      'Peak 4 viewers, 3 editors in the last week',
    );
  });

  it('puts the peak at the top and a lone point in the middle', () => {
    expect(sparkPoints([point(0, 4, 1), point(1, 2, 1)])).toBe('0.0,5.0 220.0,23.0');
    expect(sparkPoints([point(0, 4, 1)])).toBe('110.0,5.0');
  });
});
