import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { campaignWatchQuery } from '../api';
import type { CampaignSearch } from '../search-params';
import type { AllowedAction, CampaignStatus } from '../types';
import {
  MARCUS,
  makeTask,
  makeWorld,
  problem,
  renderPage,
  serveWorld,
  type World,
} from './page-test-kit';
import {
  runAxe,
  installServer,
  lastSearch,
  makeCampaign,
  navigate,
  notify,
  requestsTo,
  viewer,
} from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./page-test-kit');
  return kit.pageSdkMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@wrapt/editor', async () => (await import('./page-test-kit')).editorMock());

const { CampaignPage } = await import('./CampaignPage');

installServer();
afterEach(() => {
  cleanup();
  viewer.id = 'u-sofia';
});

const LAUNCH = '/api/v1/campaigns/MC-1:launch';

function open(world: World, search: CampaignSearch = {}) {
  serveWorld(world, (request) =>
    request.method === 'POST' && request.path === LAUNCH
      ? {
          status: 409,
          body: {
            code: 'conflict',
            module_code: 'campaigns.guard_failed',
            title: 'Guard',
            status: 409,
            guard: 'goal',
          },
        }
      : undefined,
  );
  return renderPage(() => <CampaignPage campaignKey="MC-1" search={search} />);
}

const worldWith = (status: CampaignStatus, allowed: AllowedAction[], over = {}): World =>
  makeWorld({
    campaign: makeCampaign('MC-1', {
      name: 'Dev-tool bloggers',
      status,
      allowed_actions: allowed,
      ...over,
    }),
  });

const buttons = (): string[] =>
  within(screen.getByRole('group', { name: 'Campaign actions' }))
    .getAllByRole('button')
    .map((b) => b.textContent.trim());

describe('Campaign page header', () => {
  it('shows key, status, type, owner and dates by name, with the name as the heading', async () => {
    open(worldWith('live', []));
    expect(
      await screen.findByRole('heading', { level: 2, name: 'Dev-tool bloggers' }),
    ).toBeInTheDocument();
    expect(screen.getByText('MC-1')).toBeInTheDocument();
    expect(screen.getByText('Live')).toBeInTheDocument();
    expect(screen.getByText('Paid ads')).toBeInTheDocument();
    expect(screen.getByText('Sofia Reyes')).toBeInTheDocument();
    expect(screen.getByText('Oct 6 → Nov 20')).toBeInTheDocument();
    expect(screen.queryByText('u-sofia')).toBeNull();
  });

  it('has an All campaigns button that goes back to the list', async () => {
    open(worldWith('live', []));
    await userEvent.setup().click(await screen.findByRole('button', { name: '← All campaigns' }));
    expect(navigate).toHaveBeenCalledWith({ to: '/campaigns' });
  });

  it('shows the budget as spent of planned with the percent, in one currency', async () => {
    open(
      worldWith('live', [], {
        spend_total: { amount_minor: 42000, currency: 'EUR' },
        budget_planned: { amount_minor: 250000, currency: 'EUR' },
      }),
    );
    expect(await screen.findByText('€420')).toBeInTheDocument();
    expect(screen.getByText(/of €2,500 \(17%\)/)).toBeInTheDocument();
    expect(screen.getByRole('meter', { name: 'Budget used' })).toBeInTheDocument();
  });

  it('shows a null spend as no spend, never a zero', async () => {
    open(worldWith('live', [], { spend_total: null }));
    expect((await screen.findAllByText('No spend entered')).length).toBeGreaterThan(0);
    expect(screen.queryByText(/%/)).toBeNull();
  });

  it('says "No spend entered" and prints no zero and no percent when nothing was spent', async () => {
    open(worldWith('live', []));
    expect((await screen.findAllByText('No spend entered')).length).toBeGreaterThan(0);
    expect(screen.getByText(/planned \$2,500/)).toBeInTheDocument();
    expect(screen.queryByText(/\$0/)).toBeNull();
    expect(screen.queryByText(/%/)).toBeNull();
  });

  it('shows a not-found message for an unknown campaign', async () => {
    serveWorld(makeWorld(), () => problem(404, 'not_found'));
    renderPage(() => <CampaignPage campaignKey="MC-1" />);
    expect(await screen.findByText('No campaign MC-1 was found.')).toBeInTheDocument();
  });
});

describe('Action bar', () => {
  it.each<[CampaignStatus, AllowedAction[], string[]]>([
    ['draft', ['plan'], ['Edit', 'Plan']],
    ['planned', ['launch'], ['Edit', 'Launch']],
    ['live', ['pause', 'stop', 'complete'], ['Edit', 'Pause', 'Stop…', 'Mark completed']],
    ['paused', ['resume', 'stop'], ['Edit', 'Resume', 'Stop…']],
    ['stopped', ['complete', 'measure'], ['Edit', 'Mark completed', 'Start measuring']],
    ['measuring', [], ['Edit']],
  ])('%s offers the buttons of allowed_actions', async (status, allowed, expected) => {
    open(worldWith(status, allowed));
    await screen.findByRole('heading', { level: 2 });
    expect(buttons()).toEqual(expected);
  });

  it('ignores actions other packages own (close, correct_verdict)', async () => {
    open(worldWith('measuring', ['close', 'correct_verdict']));
    await screen.findByRole('heading', { level: 2 });
    expect(buttons()).toEqual(['Edit']);
  });

  it('closed: read-only banner that promises no reopen, and no buttons, even for an admin', async () => {
    // Only the verdict correction is allowed on a closed campaign; it is not a lifecycle button.
    open(worldWith('closed', ['correct_verdict']));
    const note = await screen.findByRole('note');
    expect(note).toHaveTextContent('Closed. This campaign is read-only.');
    expect(note.textContent).not.toMatch(/reopen/i);
    expect(screen.queryByRole('group', { name: 'Campaign actions' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Edit' })).toBeNull();
  });

  it('closed: a non-admin sees the banner and no buttons at all', async () => {
    viewer.role = 'member';
    open(worldWith('closed', []));
    expect(await screen.findByRole('note')).toHaveTextContent('Closed.');
    expect(screen.queryByRole('group', { name: 'Campaign actions' })).toBeNull();
  });

  it('stopped: an admin can reopen it, a member cannot', async () => {
    open(worldWith('stopped', ['reopen']));
    await screen.findByRole('heading', { level: 2 });
    expect(buttons()).toContain('Reopen');
    cleanup();
    viewer.role = 'member';
    open(worldWith('stopped', ['reopen']));
    await screen.findByRole('heading', { level: 2 });
    expect(buttons()).not.toContain('Reopen');
  });

  it('runs a direct action with the version and shows no guard line on success', async () => {
    const world = worldWith('planned', ['launch'], { version: 4 });
    serveWorld(world, (r) =>
      r.method === 'POST' && r.path === LAUNCH ? { body: world.campaign } : undefined,
    );
    renderPage(() => <CampaignPage campaignKey="MC-1" />);
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Launch' }));
    await waitFor(() => {
      expect(requestsTo('POST', LAUNCH)).toHaveLength(1);
    });
    expect(requestsTo('POST', LAUNCH)[0]?.body).toEqual({});
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('shows the guard failure as a readable line next to the actions', async () => {
    open(worldWith('planned', ['launch']));
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Launch' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Set a primary goal before launching.',
    );
  });

  it('answers a 403 with the read-only toast, not a guard line', async () => {
    const world = worldWith('planned', ['launch']);
    serveWorld(world, (r) =>
      r.method === 'POST' && r.path === LAUNCH ? problem(403, 'forbidden') : undefined,
    );
    renderPage(() => <CampaignPage campaignKey="MC-1" />);
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Launch' }));
    await waitFor(() => {
      expect(notify).toHaveBeenCalledWith({
        title: 'You can view this campaign but not change it.',
      });
    });
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('shows a Needs review pill with the proposal when the server answers 202', async () => {
    const world = worldWith('planned', ['launch']);
    serveWorld(world, (r) =>
      r.method === 'POST' && r.path === LAUNCH
        ? {
            status: 202,
            body: { status: 'proposed', proposal: 'PC-12', review_url: '/inbox/review/PC-12' },
          }
        : undefined,
    );
    renderPage(() => <CampaignPage campaignKey="MC-1" />);
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Launch' }));
    expect(await screen.findByText('Needs review')).toBeInTheDocument();
    expect(screen.getByText(/PC-12/)).toBeInTheDocument();
    expect(notify).not.toHaveBeenCalled();
  });
});

describe('Who may edit (R5)', () => {
  const live = ['pause', 'stop'] as AllowedAction[];

  it('a reader (not owner, not team) sees no Edit and no lifecycle buttons', async () => {
    viewer.role = 'member';
    viewer.id = 'u-zed';
    open(worldWith('live', live));
    await screen.findByRole('heading', { level: 2 });
    expect(screen.queryByRole('group', { name: 'Campaign actions' })).toBeNull();
  });

  it('a team member can edit', async () => {
    viewer.role = 'member';
    viewer.id = MARCUS.id;
    open(worldWith('live', live, { team: [MARCUS] }));
    await screen.findByRole('heading', { level: 2 });
    expect(buttons()).toEqual(['Edit', 'Pause', 'Stop…']);
  });

  it('the owner can edit', async () => {
    viewer.role = 'member';
    open(worldWith('live', live));
    await screen.findByRole('heading', { level: 2 });
    expect(buttons()).toEqual(['Edit', 'Pause', 'Stop…']);
  });

  it('an admin who is not the owner can edit', async () => {
    viewer.id = 'u-zed';
    open(worldWith('live', live));
    await screen.findByRole('heading', { level: 2 });
    expect(buttons()).toEqual(['Edit', 'Pause', 'Stop…']);
  });

  it('a guest cannot edit even as the owner', async () => {
    viewer.role = 'guest';
    open(worldWith('live', live));
    await screen.findByRole('heading', { level: 2 });
    expect(screen.queryByRole('group', { name: 'Campaign actions' })).toBeNull();
  });
});

describe('Status notes', () => {
  it('stopped: says when, by whom and why', async () => {
    open(
      worldWith('stopped', [], {
        stop: { reason: 'budget', note: 'CPL too high', by: MARCUS, at: '2026-10-20T10:00:00Z' },
      }),
    );
    const note = await screen.findByRole('note');
    expect(note).toHaveTextContent('Stopped Oct 20 by Marcus Chen: Budget. CPL too high.');
  });

  it('paused: shows the pause note', async () => {
    open(worldWith('paused', [], { paused_note: 'Waiting for the new landing page' }));
    expect(await screen.findByRole('note')).toHaveTextContent('Waiting for the new landing page');
  });

  it('live: no note', async () => {
    open(worldWith('live', []));
    await screen.findByRole('heading', { level: 2 });
    expect(screen.queryByRole('note')).toBeNull();
  });
});

describe('Tabs', () => {
  const tabs = () => within(screen.getByRole('navigation', { name: 'Campaign sections' }));

  it('lists the six sections with Overview current and the task count on Tasks and links', async () => {
    open(makeWorld({ tasks: [makeTask('T-1', 'Brief'), makeTask('T-2', 'Slides')] }));
    await screen.findByRole('heading', { level: 2 });
    expect(
      tabs()
        .getAllByRole('button')
        .map((b) => b.textContent.replace(/\s*\d+$/, '')),
    ).toEqual(['Overview', 'Leads', 'Tasks and links', 'Partners', 'Readout', 'Activity']);
    expect(tabs().getByRole('button', { name: 'Overview' })).toHaveAttribute(
      'aria-current',
      'true',
    );
    expect(await tabs().findByRole('button', { name: 'Tasks and links 2' })).toBeInTheDocument();
    expect(tabs().getByRole('button', { name: 'Leads' })).toBeInTheDocument();
  });

  it('shows the partner tracker on the Partners tab, with its count', async () => {
    open(makeWorld(), { tab: 'partners' });
    expect(
      await screen.findByText(
        'This campaign has no partners. The tracker is for thought leadership and partnership campaigns.',
      ),
    ).toBeInTheDocument();
    expect(screen.queryByRole('region', { name: 'Partners' })).toBeNull();
    expect(await tabs().findByRole('button', { name: 'Partners 0' })).toBeInTheDocument();
  });

  it('puts the tab in the URL, and drops it for Overview', async () => {
    open(makeWorld(), { tab: 'work' });
    const user = userEvent.setup();
    await screen.findByRole('heading', { level: 2 });
    await user.click(tabs().getByRole('button', { name: 'Leads' }));
    expect(lastSearch({ tab: 'work' })).toEqual({ tab: 'leads' });
    await user.click(tabs().getByRole('button', { name: 'Overview' }));
    expect(lastSearch({ tab: 'leads' })).toEqual({});
  });

  it('Leads and Readout tabs render their panels, not an empty slot', async () => {
    const world = makeWorld();
    serveWorld(world);
    const view = renderPage(() => <CampaignPage campaignKey="MC-1" search={{ tab: 'leads' }} />);
    expect(await screen.findByRole('group', { name: 'Attribution model' })).toBeInTheDocument();
    expect(screen.queryByText(/Arrives with/)).toBeNull();
    view.unmount();
    renderPage(() => <CampaignPage campaignKey="MC-1" search={{ tab: 'readout' }} />);
    await waitFor(() => {
      expect(screen.queryByText('Loading the readouts…')).toBeNull();
    });
    expect(screen.queryByText(/Arrives with/)).toBeNull();
  });

  it('Activity shows the shell stream of the campaign', async () => {
    open(makeWorld(), { tab: 'activity' });
    const stream = await screen.findByTestId('activity-stream');
    expect(stream).toHaveAttribute('data-subject', 'MC-1');
  });
});

describe('The board hand-off', () => {
  it('?action=stop opens the stop dialog on a campaign that can be stopped', async () => {
    open(worldWith('live', ['pause', 'stop']), { action: 'stop' });
    expect(await screen.findByRole('dialog', { name: 'Stop MC-1?' })).toBeInTheDocument();
  });

  it('?action=stop does nothing when the viewer cannot stop it', async () => {
    viewer.role = 'member';
    viewer.id = 'u-zed';
    open(worldWith('live', ['pause', 'stop']), { action: 'stop' });
    await screen.findByRole('heading', { level: 2 });
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('the Stop… button opens the same dialog', async () => {
    open(worldWith('live', ['pause', 'stop']));
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Stop…' }));
    expect(await screen.findByRole('dialog', { name: 'Stop MC-1?' })).toBeInTheDocument();
  });

  it('closing the dialog clears action=stop from the URL', async () => {
    open(worldWith('live', ['pause', 'stop']), { action: 'stop' });
    await screen.findByRole('dialog', { name: 'Stop MC-1?' });
    await userEvent.setup().click(screen.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(lastSearch({ action: 'stop' })).toEqual({});
  });
});

describe('Live updates independent of the entity version (decision 11)', () => {
  it('refetches the measurement panels on a same-version event of the campaign topic', async () => {
    const world = makeWorld();
    serveWorld(world);
    const { client } = renderPage(() => (
      <CampaignPage campaignKey="MC-1" search={{ tab: 'readout' }} />
    ));
    const base = '/api/v1/campaigns/MC-1';
    await waitFor(() => {
      expect(requestsTo('GET', `${base}/readouts`)).toHaveLength(1);
    });
    await waitFor(() => {
      expect(requestsTo('GET', `${base}/measurement`).length).toBeGreaterThan(0);
    });
    // The first load of the watch list is not a change: wait until it has been read once.
    const watchKey = campaignWatchQuery('MC-1').queryKey;
    await waitFor(() => {
      expect(client.getQueryData(watchKey)).toBeDefined();
    });
    const readouts = requestsTo('GET', `${base}/readouts`).length;
    const measurements = requestsTo('GET', `${base}/measurement`).length;
    // A lead or readout write: a `change` frame on collection:campaigns, the version unchanged.
    await client.invalidateQueries({ queryKey: watchKey });
    await waitFor(() => {
      expect(requestsTo('GET', `${base}/readouts`).length).toBeGreaterThan(readouts);
    });
    await waitFor(() => {
      expect(requestsTo('GET', `${base}/measurement`).length).toBeGreaterThan(measurements);
    });
  });
});

describe('Campaign page accessibility', () => {
  it.each(['overview', 'leads', 'work', 'partners', 'readout', 'activity'] as const)(
    'has no serious axe violations on the %s tab',
    async (tab) => {
      open(worldWith('live', ['pause', 'stop']), tab === 'overview' ? {} : { tab });
      await screen.findByRole('heading', { level: 2, name: 'Dev-tool bloggers' });
      expect(await runAxe(document.body)).toEqual([]);
    },
  );

  it('marks the active section and gives every tab a keyboard path', async () => {
    open(worldWith('live', []), { tab: 'work' });
    const nav = await screen.findByRole('navigation', { name: 'Campaign sections' });
    const current = within(nav)
      .getAllByRole('button')
      .filter((b) => b.getAttribute('aria-current') === 'true');
    expect(current.map((b) => b.textContent)).toEqual([expect.stringContaining('Tasks and links')]);
    const user = userEvent.setup();
    const leads = within(nav).getByRole('button', { name: 'Leads' });
    leads.focus();
    await user.keyboard('{Enter}');
    expect(lastSearch({ tab: 'work' })).toEqual({ tab: 'leads' });
  });
});
