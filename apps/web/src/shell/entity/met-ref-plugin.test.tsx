import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import type { RefComponentProps } from '../sdk';
import { EntityLink } from './EntityLink';

const mocks = vi.hoisted(() => ({ product: true, analytics: true, ab: true }));

// The install state of Product Analytics and the Analytics base (PL7): the leaf hook answers from the test.
vi.mock('../plugins/use-plugin-enabled', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../plugins/use-plugin-enabled')>()),
  usePluginEnabled: (plugin: string) => {
    if (plugin === 'product-analytics') return mocks.product;
    if (plugin === 'analytics') return mocks.analytics;
    if (plugin === 'ab-tests') return mocks.ab;
    return true;
  },
}));

beforeEach(() => {
  mocks.product = true;
  mocks.analytics = true;
  mocks.ab = true;
});

function MetricCard({ refId }: RefComponentProps) {
  return <p>Hover card of {refId}</p>;
}

/** The fixture modules with a hover card on the metric spec; `product.enabled` stays on. */
const withMetricCard = () =>
  createFixtureModules().map((module) =>
    module.id === 'product' && module.refs
      ? { ...module, refs: module.refs.map((spec) => ({ ...spec, HoverCard: MetricCard })) }
      : module,
  );

function Page() {
  return (
    <div>
      <EntityLink refId="MET-3">Activation rate</EntityLink>
      <EntityLink refId="T-205">Open T-205</EntityLink>
    </div>
  );
}

const render = () =>
  renderLinks(Page, {
    services: createFixtureServices({ role: 'admin', modules: withMetricCard() }),
  });

describe('MET references with Product Analytics off (PL7)', () => {
  it('links a metric and shows its hover card while the plugin is enabled', async () => {
    const user = userEvent.setup();
    await render();
    const link = screen.getByRole('link', { name: 'Activation rate' });
    expect(link).toHaveAttribute('href', '/r/MET-3');
    await user.hover(link);
    expect(await screen.findByText('Hover card of MET-3')).toBeVisible();
  });

  it('shows a metric as plain text with no hover card while the plugin is not enabled', async () => {
    const user = userEvent.setup();
    mocks.product = false;
    await render();
    expect(screen.getByText('Activation rate')).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Activation rate' })).toBeNull();
    await user.hover(screen.getByText('Activation rate'));
    expect(screen.queryByText('Hover card of MET-3')).toBeNull();
    // Other refs are untouched.
    expect(screen.getByRole('link', { name: 'Open T-205' })).toHaveAttribute('href', '/r/T-205');
  });

  it('shows a metric as plain text while the Analytics base is off and Product Analytics is on', async () => {
    const user = userEvent.setup();
    mocks.analytics = false;
    await render();
    expect(screen.getByText('Activation rate')).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Activation rate' })).toBeNull();
    await user.hover(screen.getByText('Activation rate'));
    expect(screen.queryByText('Hover card of MET-3')).toBeNull();
  });
});

describe('AB and FF references with A/B Tests off (PL7)', () => {
  function AbPage() {
    return (
      <div>
        <EntityLink refId="AB-13">Onboarding test</EntityLink>
        <EntityLink refId="FF-2">Checkout flag</EntityLink>
        <EntityLink refId="MET-3">Activation rate</EntityLink>
      </div>
    );
  }
  const renderAb = () =>
    renderLinks(AbPage, {
      services: createFixtureServices({ role: 'admin', modules: createFixtureModules() }),
    });

  it('links a test and a flag while the plugin is enabled', async () => {
    await renderAb();
    expect(screen.getByRole('link', { name: 'Onboarding test' })).toHaveAttribute(
      'href',
      '/r/AB-13',
    );
    expect(screen.getByRole('link', { name: 'Checkout flag' })).toHaveAttribute('href', '/r/FF-2');
  });

  it('shows a test and a flag as plain text while the plugin is not enabled', async () => {
    const user = userEvent.setup();
    mocks.ab = false;
    await renderAb();
    expect(screen.getByText('Onboarding test')).toBeInTheDocument();
    expect(screen.getByText('Checkout flag')).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Onboarding test' })).toBeNull();
    expect(screen.queryByRole('link', { name: 'Checkout flag' })).toBeNull();
    await user.hover(screen.getByText('Onboarding test'));
    // Other plugins' refs are untouched.
    expect(screen.getByRole('link', { name: 'Activation rate' })).toHaveAttribute(
      'href',
      '/r/MET-3',
    );
  });
});
