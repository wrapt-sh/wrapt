import type { CreatedPat, Page, PatSummary } from '@wrapt/api-client/platform';
import type { Meta, StoryObj } from '@storybook/react-vite';
import { expect, screen, userEvent, within } from 'storybook/test';
import { initialTokens } from '@/mocks/fixtures';
import { answer, createStoryApi, problem, withQueries } from '@/shell/states/story-support';
import { createFixtureServices } from '@/test/fixtures/services';
import { withShell } from '@/test/with-shell';
import { tokensQuery } from './queries';
import { TokensSection } from './TokensSection';

const meta = {
  title: 'Shell/Settings/Tokens',
  component: TokensSection,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof TokensSection>;
export default meta;

type Story = StoryObj<typeof meta>;

const created: CreatedPat = {
  id: '0192f3a0-0000-7000-8000-0000000000c1',
  token: 'hpat_story_0001_not-a-real-secret',
  name: 'Release bot',
  scopes: ['tasks:read'],
  expires_at: '2027-01-21T10:00:00Z',
};

const api = createStoryApi({
  'POST /api/v1/me/tokens': () => answer(created, 201),
});
const services = createFixtureServices({ role: 'member', api });
const seeded = (items: PatSummary[], withServices = services) =>
  withQueries(withServices, (client) => {
    const page: Page<PatSummary> = { items, next_cursor: null };
    client.setQueryData(tokensQuery(withServices.api).queryKey, page);
  });

export const List: Story = {
  decorators: [seeded(initialTokens()), withShell({ services, url: '/settings/tokens' })],
  play: async ({ canvasElement }) => {
    const view = within(canvasElement);
    await expect(await view.findByText('digest-agent')).toBeVisible();
    await expect(view.getByRole('button', { name: 'Create token' })).toBeVisible();
  },
};

export const Empty: Story = {
  decorators: [seeded([]), withShell({ services, url: '/settings/tokens' })],
  play: async ({ canvasElement }) => {
    await expect(await within(canvasElement).findByText('No tokens yet')).toBeVisible();
  },
};

/** The form: name, scopes (the cli default, or limited), expiry. */
export const CreateDialog: Story = {
  decorators: [seeded(initialTokens()), withShell({ services, url: '/settings/tokens' })],
  play: async ({ canvasElement }) => {
    await userEvent.click(
      await within(canvasElement).findByRole('button', { name: 'Create token' }),
    );
    const dialog = await screen.findByRole('dialog', { name: 'Create a token' });
    await userEvent.click(within(dialog).getByRole('switch', { name: 'Limit scopes' }));
    await expect(within(dialog).getByRole('switch', { name: 'tasks:read' })).toBeVisible();
    await expect(within(dialog).getByLabelText('Expires in (days)')).toHaveValue('90');
  },
};

/** The token appears once, with Copy and the warning. */
export const TokenShownOnce: Story = {
  decorators: [seeded(initialTokens()), withShell({ services, url: '/settings/tokens' })],
  play: async ({ canvasElement }) => {
    await userEvent.click(
      await within(canvasElement).findByRole('button', { name: 'Create token' }),
    );
    const dialog = await screen.findByRole('dialog', { name: 'Create a token' });
    await userEvent.type(within(dialog).getByLabelText('Name'), 'Release bot');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Create token' }));
    const shown = await screen.findByRole('dialog', { name: 'Token created' });
    await expect(within(shown).getByLabelText('Your new token')).toHaveValue(created.token);
    await expect(within(shown).getByText(/You won't see it again/)).toBeVisible();
    await expect(within(shown).getByRole('button', { name: 'Copy' })).toBeVisible();
  },
};

const stepUpServices = createFixtureServices({
  role: 'member',
  api: createStoryApi({
    'POST /api/v1/me/tokens': () => problem(403, 'step_up_required'),
  }),
});

/** Create answered `step_up_required`: the shared prompt, linking back to this page. */
export const StepUpRequired: Story = {
  decorators: [
    seeded(initialTokens(), stepUpServices),
    withShell({ services: stepUpServices, url: '/settings/tokens' }),
  ],
  play: async ({ canvasElement }) => {
    await userEvent.click(
      await within(canvasElement).findByRole('button', { name: 'Create token' }),
    );
    const dialog = await screen.findByRole('dialog', { name: 'Create a token' });
    await userEvent.type(within(dialog).getByLabelText('Name'), 'CI');
    await userEvent.click(within(dialog).getByRole('button', { name: 'Create token' }));
    await expect(await within(dialog).findByText("Confirm it's you")).toBeVisible();
    await expect(within(dialog).getByRole('link', { name: 'Sign in again' })).toHaveAttribute(
      'href',
      expect.stringContaining('/auth/login?step_up=1&return='),
    );
  },
};
