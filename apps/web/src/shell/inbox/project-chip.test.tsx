import { screen, within } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { mockReview, resetMockReview } from '@/mocks/review';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { mockBootstrap } from '@/shell/mocks/user';
import { inboxUser, openInbox, required, setupInboxTests } from '@/test/inbox-app';
import { raiseMockItem } from '@/mocks/inbox';
import type { Proposal } from '@/shell/review/api';

setupInboxTests();

const DEFAULT_ID = '019a0000-0000-7000-8000-000000000001';
const HALCYON_ID = '019a0000-0000-7000-8000-000000000002';

function boot(slugs: ('default' | 'halcyon')[]) {
  initProjects({
    ...mockBootstrap,
    isolation: true,
    projects: slugs.map((slug) => ({
      id: slug === 'default' ? DEFAULT_ID : HALCYON_ID,
      slug,
      name: slug === 'default' ? 'Default' : 'Halcyon',
      role: 'member' as const,
      modules: [],
    })),
  });
}

beforeEach(() => {
  resetMockReview();
  resetProjects();
});
afterEach(() => {
  resetProjects();
});

const rowOf = (name: string) =>
  required(screen.getByText(name).closest<HTMLElement>('[role="row"]'));

describe('project chips on Inbox and review rows (PJ2 D7)', () => {
  it('shows the project name on an Inbox row when the person has two projects', async () => {
    boot(['default', 'halcyon']);
    raiseMockItem(inboxUser.id, { title: 'Pricing review is due', project_id: HALCYON_ID });
    await openInbox('/inbox');
    await screen.findByText('Pricing review is due');
    expect(within(rowOf('Pricing review is due')).getByText('Halcyon')).toBeInTheDocument();
    expect(rowOf('Pricing review is due')).not.toHaveTextContent(HALCYON_ID);
  });

  it('hides the chip with one project and for an item without a project', async () => {
    boot(['halcyon']);
    raiseMockItem(inboxUser.id, { title: 'Pricing review is due', project_id: HALCYON_ID });
    await openInbox('/inbox');
    await screen.findByText('Pricing review is due');
    expect(within(rowOf('Pricing review is due')).queryByText('Halcyon')).toBeNull();
  });

  it('shows the project on a review row, hidden with one project', async () => {
    boot(['default', 'halcyon']);
    const proposal = required(mockReview.items.get('PC-1')) as Proposal & {
      project_id?: string | null;
    };
    proposal.project_id = HALCYON_ID;
    const app = await openInbox('/inbox/review');
    const list = await screen.findByRole('list', { name: 'Review proposals' });
    const row = required(
      within(list)
        .getByRole('link', { name: /^Open PC-1:/ })
        .closest<HTMLElement>('[data-proposal-key]'),
    );
    expect(within(row).getByText('Halcyon')).toBeInTheDocument();
    app.unmount();
    boot(['halcyon']);
    const again = await openInbox('/inbox/review');
    const list2 = await screen.findByRole('list', { name: 'Review proposals' });
    expect(within(list2).queryByText('Halcyon')).toBeNull();
    again.unmount();
  });
});
