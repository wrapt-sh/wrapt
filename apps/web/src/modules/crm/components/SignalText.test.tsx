import { render, screen } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { KindChips, visibleKinds } from './CompanyTimeline';
import { SignalText } from './SignalRow';

const mocks = vi.hoisted(() => ({ web: true, product: true, ab: true }));

vi.mock('@tanstack/react-router', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@tanstack/react-router')>()),
  useRouter: () => ({
    getMatchedRoutes: () => [[], {}, {}],
    navigate: () => Promise.resolve(),
  }),
}));

// The install state of Web Analytics (PL7): the SDK hook answers from the test.
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useModuleEnabled: () => true,
  usePluginEnabled: (plugin: string) =>
    plugin === 'web-analytics'
      ? mocks.web
      : plugin === 'product-analytics'
        ? mocks.product
        : plugin === 'ab-tests'
          ? mocks.ab
          : true,
}));

beforeEach(() => {
  mocks.web = true;
  mocks.product = true;
  mocks.ab = true;
});

const signal = {
  text: 'Kestrel visited pricing',
  evidence: { module: 'web' as const, target: '/web?date=2026-10-27', label: 'Open in Web' },
};

describe('Web links in the CRM with Web Analytics off (PL7)', () => {
  it('links a Web signal to the Web screen while the plugin is enabled', () => {
    render(<SignalText signal={signal} />);
    expect(screen.getByRole('link', { name: 'Kestrel visited pricing' })).toHaveAttribute(
      'href',
      '/web?date=2026-10-27',
    );
  });

  it('shows a Web signal as plain text while the plugin is not enabled', () => {
    mocks.web = false;
    render(<SignalText signal={signal} />);
    expect(screen.getByText('Kestrel visited pricing')).toBeInTheDocument();
    expect(screen.queryByRole('link')).toBeNull();
  });

  it('shows the Web timeline chip while the plugin is enabled', () => {
    render(<KindChips kinds={[]} onChange={() => undefined} />);
    expect(screen.getByRole('button', { name: 'Web' })).toBeInTheDocument();
  });

  it('hides the Web timeline chip and keeps the others while the plugin is not enabled', () => {
    mocks.web = false;
    render(<KindChips kinds={[]} onChange={() => undefined} />);
    expect(screen.queryByRole('button', { name: 'Web' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Product' })).toBeInTheDocument();
  });

  it('drops a Web filter picked before the plugin went off from the query and the chips', () => {
    mocks.web = false;
    const kinds = visibleKinds(['web', 'product'], {
      meetings: true,
      web: false,
      product: true,
      ab: true,
    });
    expect(kinds).toEqual(['product']);
    render(
      <KindChips
        kinds={visibleKinds(['web'], { meetings: true, web: false, product: true, ab: true })}
        onChange={() => undefined}
      />,
    );
    // Nothing is selected, so "All" shows as pressed.
    expect(screen.getByRole('button', { name: 'All' })).toHaveAttribute('aria-pressed', 'true');
  });

  it('keeps the Web filter while the plugin is enabled', () => {
    expect(
      visibleKinds(['web', 'meeting'], { meetings: true, web: true, product: true, ab: true }),
    ).toEqual(['web', 'meeting']);
    expect(
      visibleKinds(['web', 'meeting'], { meetings: false, web: true, product: true, ab: true }),
    ).toEqual(['web']);
  });
});

const productSignal = {
  text: 'Kestrel hit the activation metric',
  evidence: {
    module: 'product' as const,
    target: '/product/metrics/MET-3',
    label: 'Open in Product',
  },
};

describe('Product links in the CRM with Product Analytics off (PL7)', () => {
  it('links a Product signal to the Product screen while the plugin is enabled', () => {
    render(<SignalText signal={productSignal} />);
    expect(screen.getByRole('link', { name: 'Kestrel hit the activation metric' })).toHaveAttribute(
      'href',
      '/product/metrics/MET-3',
    );
  });

  it('shows a Product signal as plain text while the plugin is not enabled', () => {
    mocks.product = false;
    render(<SignalText signal={productSignal} />);
    expect(screen.getByText('Kestrel hit the activation metric')).toBeInTheDocument();
    expect(screen.queryByRole('link')).toBeNull();
  });

  it('hides only the Product timeline chip while the plugin is not enabled', () => {
    mocks.product = false;
    render(<KindChips kinds={[]} onChange={() => undefined} />);
    expect(screen.queryByRole('button', { name: 'Product' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Web' })).toBeInTheDocument();
  });

  it('shows the Product timeline chip while the plugin is enabled', () => {
    render(<KindChips kinds={[]} onChange={() => undefined} />);
    expect(screen.getByRole('button', { name: 'Product' })).toBeInTheDocument();
  });

  it('drops a Product filter picked before the plugin went off', () => {
    expect(
      visibleKinds(['product', 'web'], { meetings: true, web: true, product: false, ab: true }),
    ).toEqual(['web']);
    expect(
      visibleKinds(['product'], { meetings: true, web: true, product: true, ab: true }),
    ).toEqual(['product']);
  });
});

describe('A/B timeline chip with A/B Tests off (PL7)', () => {
  it('shows the A/B chip while the plugin is enabled', () => {
    render(<KindChips kinds={[]} onChange={() => undefined} />);
    expect(screen.getByRole('button', { name: 'A/B' })).toBeInTheDocument();
  });

  it('hides only the A/B chip while the plugin is not enabled', () => {
    mocks.ab = false;
    render(<KindChips kinds={[]} onChange={() => undefined} />);
    expect(screen.queryByRole('button', { name: 'A/B' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Product' })).toBeInTheDocument();
  });

  it('drops an A/B filter picked before the plugin went off', () => {
    expect(
      visibleKinds(['ab', 'web'], { meetings: true, web: true, product: true, ab: false }),
    ).toEqual(['web']);
    expect(visibleKinds(['ab'], { meetings: true, web: true, product: true, ab: true })).toEqual([
      'ab',
    ]);
  });
});
