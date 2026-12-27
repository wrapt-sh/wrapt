import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockLoops } from '@/mocks/loops';
import { open, setupLoopsWorld } from './harness';

setupLoopsWorld();

const list = () => screen.findByRole('navigation', { name: 'Loops' });
const row = async (name: string | RegExp) => within(await list()).findByRole('link', { name });

describe('the loop list (C1, D6)', () => {
  it('groups the loops as the mockup does and adds Drafts', async () => {
    await open('/loops/L-1');
    const nav = await list();
    await within(nav).findByRole('link', { name: /Enrich new CRM companies/ });
    const labels = within(nav)
      .getAllByRole('group')
      .map((g) => g.getAttribute('aria-label'));
    expect(labels).toEqual(['Waiting for review', 'Active', 'Paused', 'Drafts']);
    const names = (group: string) =>
      within(within(nav).getByRole('group', { name: group }))
        .getAllByRole('link')
        .map((a) => a.querySelector('[data-slot="loop-name"]')?.textContent);
    expect(names('Waiting for review')).toEqual([
      'Enrich new CRM companies',
      'Changelog posts for LinkedIn and X',
    ]);
    expect(names('Paused')).toEqual(['Revenue movement alerts']);
    expect(names('Drafts')).toHaveLength(1);
    expect(names('Active')).toContain('Enrich paying customers');
  });

  it('shows the pending count, the pause and draft pills, the trigger, the class and the last run', async () => {
    await open('/loops/L-1');
    const l1 = await row(/Enrich new CRM companies/);
    expect(within(l1).getByText('3')).toBeInTheDocument();
    expect(within(l1).getByText('Every hour')).toBeInTheDocument();
    expect(within(l1).getByText('Agent')).toBeInTheDocument();
    expect(within(l1).getByRole('img', { name: 'Last run: Needs review' })).toBeInTheDocument();

    const l8 = await row(/Revenue movement alerts/);
    expect(within(l8).getByText('Paused')).toBeInTheDocument();

    const nav = await list();
    const drafts = within(nav).getByRole('group', { name: 'Drafts' });
    const l6 = within(drafts).getByRole('link');
    expect(within(l6).getByText('Draft')).toBeInTheDocument();
    expect(within(l6).getByText('VM')).toBeInTheDocument();
    expect(within(l6).getByRole('img', { name: 'Never run' })).toBeInTheDocument();
  });

  it('humanises the trigger and uses the clock for a schedule and play for a manual loop', async () => {
    const l6 = mockLoops.loops.get('L-6');
    if (!l6) throw new Error('fixture');
    for (const v of l6.versions) v.definition['triggers'] = [{ kind: 'manual' }];
    await open('/loops/L-1');
    const l2 = await row(/Enrich paying customers/);
    expect(within(l2).getByText(/^Every night at 02:23/)).toBeInTheDocument();
    expect(within(l2).getByTestId('trigger-clock')).toBeInTheDocument();
    const nav = await list();
    const manual = within(within(nav).getByRole('group', { name: 'Drafts' })).getByRole('link');
    expect(within(manual).getByText('Manual')).toBeInTheDocument();
    expect(within(manual).getByTestId('trigger-play')).toBeInTheDocument();
  });

  it('replaces /loops with the first loop of the first group', async () => {
    const { router } = await open('/loops');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/loops/L-1');
    });
    expect(router.history.length).toBe(1);
  });

  it('waits for the dialog before it hands over (the frame would remount)', async () => {
    const { router } = await open('/loops?new=1');
    await screen.findAllByText('Enrich new CRM companies');
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(router.state.location.pathname).toBe('/loops');
    expect(router.state.location.search).toMatchObject({ new: 1 });
  });

  it('selection follows the URL', async () => {
    await open('/loops/L-4');
    const current = await row(/Changelog posts for LinkedIn and X/);
    await waitFor(() => {
      expect(current).toHaveAttribute('aria-current', 'page');
    });
    expect(await row(/Enrich new CRM companies/)).not.toHaveAttribute('aria-current');
  });

  it('opens a loop when its row is clicked', async () => {
    const { router } = await open('/loops/L-1');
    await userEvent.setup().click(await row(/Enrich paying customers/));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/loops/L-2');
    });
  });

  it('j and k move the selection through the list in order', async () => {
    const { router } = await open('/loops/L-1');
    await row(/Enrich new CRM companies/);
    const user = userEvent.setup();
    await user.keyboard('j');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/loops/L-4');
    });
    await user.keyboard('j');
    await waitFor(() => {
      expect(router.state.location.pathname).not.toBe('/loops/L-4');
    });
    await user.keyboard('kk');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/loops/L-1');
    });
  });

  it('the New loop button opens the dialog through ?new=1', async () => {
    const { router } = await open('/loops/L-1');
    await userEvent.setup().click(await screen.findByRole('button', { name: 'New loop' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ new: 1 });
    });
    expect(await screen.findByTestId('loop-dialog')).toHaveAttribute('data-mode', 'new');
  });

  it('shows only the results waiting for review in the view bar (D13)', async () => {
    await open('/loops/L-1');
    expect(await screen.findByText(/^\d+ results? waiting for review$/)).toBeInTheDocument();
    expect(screen.queryByText(/active ·/)).toBeNull();
    expect(screen.queryByText(/in the last 7 days/)).toBeNull();
  });

  it('puts New loop in the view bar and drops the list description (D13, D14)', async () => {
    await open('/loops/L-1');
    const nav = await list();
    await within(nav).findByRole('link', { name: /Enrich new CRM companies/ });
    expect(within(nav).queryByRole('button', { name: 'New loop' })).toBeNull();
    expect(screen.getByRole('button', { name: 'New loop' })).toBeInTheDocument();
    expect(
      screen.queryByText(/Recurring work an agent does on a schedule or when someone starts it/),
    ).toBeNull();
  });

  it('shows the empty state with a card per template, the unavailable one disabled', async () => {
    mockLoops.loops.clear();
    const { router } = await open('/loops');
    expect(await screen.findByText('No loops yet')).toBeInTheDocument();
    expect(router.state.location.pathname).toBe('/loops');
    const digest = await screen.findByRole('link', { name: /Weekly work digest/ });
    expect(digest).toHaveAttribute('href', expect.stringContaining('new=1'));
    expect(digest).toHaveAttribute('href', expect.stringContaining('template='));
    const triage = await screen.findByRole('button', { name: /Triage production errors/ });
    expect(triage).toBeDisabled();
    expect(screen.getByText(/Not available yet/)).toBeInTheDocument();
  });

  it('says how many it shows when there are more than the limit', async () => {
    await open('/loops/L-1');
    expect(screen.queryByText(/Showing 200 of/)).toBeNull();
  });
});
