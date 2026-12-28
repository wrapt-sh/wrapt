import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { open, setupProductWorld } from './harness';

setupProductWorld();

// The annotations of the mock server have fixed dates: by the real clock they leave the chart.
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-10-20T12:00:00Z'));
});
afterEach(() => {
  vi.useRealTimers();
});

// Home's metric tiles (SHL-FR-42) left Home with the Launchpad (2026-12-10, plan D1); the
// metrics stay on Product analytics.
describe('Product keyboard (DT6b I5b, PRD-07 §6)', () => {
  it('opens the tabs with 1 to 7', async () => {
    const user = userEvent.setup();
    const { router } = await open('/product');
    await screen.findByRole('group', { name: 'Metrics on this dashboard' });
    await user.keyboard('2');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/product/funnels');
    });
    await user.keyboard('6');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/product/catalog');
    });
    await user.keyboard('1');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/product');
    });
  });

  it('m focuses the metric picker and s opens the segment menu', async () => {
    const user = userEvent.setup();
    await open('/product');
    const group = await screen.findByRole('group', { name: 'Metrics on this dashboard' });
    await user.keyboard('m');
    await waitFor(() => {
      expect(within(group).getAllByRole('button')[0]).toHaveFocus();
    });
    await user.keyboard('s');
    expect(await screen.findByRole('menuitemradio', { name: 'None' })).toBeVisible();
  });

  it('e opens the drawer of the annotation under the pointer', async () => {
    const user = userEvent.setup();
    const { router } = await open('/product');
    const marker = await screen.findByRole('button', { name: /^Annotation 1:/ });
    // Without a marker under the pointer, `e` does nothing.
    await user.keyboard('e');
    expect(router.state.location.search).not.toHaveProperty('annotation');
    await user.hover(marker);
    await user.keyboard('e');
    await waitFor(() => {
      expect(router.state.location.search).toHaveProperty('annotation');
    });
    expect(await screen.findByRole('dialog')).toBeVisible();
  });

  it('finds a metric from the palette by name or MET key and opens its page', async () => {
    const user = userEvent.setup();
    const { router } = await open('/product');
    await user.keyboard('{Control>}k{/Control}');
    const box = await screen.findByRole('combobox', { name: 'Search or run a command' });
    await user.type(box, '>Find metric');
    await user.click(await screen.findByRole('option', { name: /^Find metric/ }));
    await user.type(await screen.findByRole('combobox'), 'MET-3');
    await user.click(await screen.findByRole('option', { name: /Imports \/ week/ }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/product/metrics/MET-3');
    });
    act(() => undefined);
  });
});
