import { screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { createFixtureModules } from '@/test/fixtures/modules';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderLinks } from '@/test/render-links';
import { entityKey } from '@wrapt/api-client/query';
import { defineModule, type RefComponentProps } from '../sdk';
import { EntityLink } from './EntityLink';

const mocks = vi.hoisted(() => ({ campaigns: true }));

// The install state of Campaigns (PL7): the leaf hook answers from the test.
vi.mock('../plugins/use-plugin-enabled', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../plugins/use-plugin-enabled')>()),
  usePluginEnabled: (plugin: string) => (plugin === 'campaigns' ? mocks.campaigns : true),
}));

beforeEach(() => {
  mocks.campaigns = true;
});

function CampaignCard({ refId }: RefComponentProps) {
  return <p>Hover card of {refId}</p>;
}

/** The fixture modules plus a Campaigns module whose campaign spec has a hover card. */
const withCampaignCard = () => [
  ...createFixtureModules(),
  defineModule({
    id: 'campaigns',
    label: 'Campaigns',
    icon: 'campaigns',
    basePath: '/campaigns',
    nav: { placement: 'top', order: 120 },
    refs: [
      {
        prefix: 'MC',
        kind: 'campaign',
        collection: 'campaigns',
        route: (ref) => ({ to: '/campaigns/$key', params: { key: ref } }),
        entityQuery: (ref) => ({
          queryKey: entityKey('campaigns', ref) as readonly ['campaigns', 'entity', string],
        }),
        ChipIcon: () => null,
        HoverCard: CampaignCard,
      },
    ],
  }),
];

function Page() {
  return (
    <div>
      <EntityLink refId="MC-4">Reddit launch</EntityLink>
      <EntityLink refId="T-205">Open T-205</EntityLink>
    </div>
  );
}

const render = () =>
  renderLinks(Page, {
    services: createFixtureServices({ role: 'admin', modules: withCampaignCard() }),
  });

describe('MC references with Campaigns off (PL7)', () => {
  it('links a campaign and shows its hover card while the plugin is enabled', async () => {
    const user = userEvent.setup();
    await render();
    const link = screen.getByRole('link', { name: 'Reddit launch' });
    expect(link).toHaveAttribute('href', '/r/MC-4');
    await user.hover(link);
    expect(await screen.findByText('Hover card of MC-4')).toBeVisible();
  });

  it('shows a campaign as plain text with no hover card while the plugin is not enabled', async () => {
    const user = userEvent.setup();
    mocks.campaigns = false;
    await render();
    expect(screen.getByText('Reddit launch')).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: 'Reddit launch' })).toBeNull();
    await user.hover(screen.getByText('Reddit launch'));
    expect(screen.queryByText('Hover card of MC-4')).toBeNull();
    expect(screen.getByRole('link', { name: 'Open T-205' })).toHaveAttribute('href', '/r/T-205');
  });
});
