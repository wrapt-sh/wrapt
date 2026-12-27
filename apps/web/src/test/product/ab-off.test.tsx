import { screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { mockProduct } from '@/mocks/product-analytics';
import { open, server, setupProductWorld } from './harness';

/*
 * Product Analytics with the A/B Tests plugin off (PL7): the "Worth an A/B test" hint links to
 * the A/B screens, so while A/B is not enabled it is plain text. With A/B on it is unchanged.
 */

const mocks = vi.hoisted(() => ({ ab: true }));

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  usePluginEnabled: (plugin: string) => (plugin === 'ab-tests' ? mocks.ab : true),
}));

setupProductWorld();

const READOUT = '00000000-0000-7000-8000-000000000803';

/** The mock's weeks end on Oct 12 2026; the range of the queries is read from the clock. */
beforeEach(() => {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date('2026-10-20T12:00:00Z'));
  mocks.ab = true;
  const readout = mockProduct.readouts.find((r) => r.annotation_id === READOUT);
  if (!readout) throw new Error('no readout');
  Object.assign(readout, { flags: ['worth_ab_test'] });
});
afterEach(() => {
  vi.useRealTimers();
  server.events.removeAllListeners();
});

describe('Worth an A/B test hint with A/B Tests off (PL7)', () => {
  it('links the hint in the change drawer while the plugin is enabled', async () => {
    await open(`/product/changes?annotation=${READOUT}`);
    const drawer = within(await screen.findByRole('dialog'));
    expect(await drawer.findByRole('link', { name: 'Worth an A/B test' })).toHaveAttribute(
      'href',
      '/ab',
    );
  });

  it('shows the hint in the change drawer as plain text while the plugin is not enabled', async () => {
    mocks.ab = false;
    await open(`/product/changes?annotation=${READOUT}`);
    const drawer = within(await screen.findByRole('dialog'));
    expect(await drawer.findByText('Worth an A/B test')).toBeVisible();
    expect(drawer.queryByRole('link', { name: 'Worth an A/B test' })).toBeNull();
  });

  it('links the hint in "What moved" while the plugin is enabled', async () => {
    await open('/product?metric=MET-2');
    const region = within(
      await screen.findByRole('region', { name: 'What moved activation rate' }),
    );
    expect(await region.findByRole('link', { name: 'Worth an A/B test' })).toHaveAttribute(
      'href',
      '/ab',
    );
  });

  it('shows the hint in "What moved" as plain text while the plugin is not enabled', async () => {
    mocks.ab = false;
    await open('/product?metric=MET-2');
    const region = within(
      await screen.findByRole('region', { name: 'What moved activation rate' }),
    );
    // The plain text shares its span with the confidence text, so match a part of it.
    expect(await region.findByText(/Worth an A\/B test/)).toBeVisible();
    expect(region.queryByRole('link', { name: 'Worth an A/B test' })).toBeNull();
  });
});
