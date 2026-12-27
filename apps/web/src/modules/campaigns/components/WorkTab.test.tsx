import { entityKey, listKey } from '@wrapt/api-client/query';
import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  MARCUS,
  makeLink,
  makeSpend,
  makeTask,
  makeWorld,
  peekOpen,
  problem,
  renderPage,
  serveWorld,
  type World,
} from './page-test-kit';
import { installServer, makeCampaign, notify, requestsTo, viewer } from './test-kit';

// The install state of Tasks (PL7): the SDK hook answers from the test.
const plugins = vi.hoisted(() => ({ tasks: true }));
vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./page-test-kit');
  return {
    ...kit.pageSdkMock(await importOriginal<Record<string, unknown>>()),
    usePluginEnabled: (plugin: string) => (plugin === 'tasks' ? plugins.tasks : true),
  };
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
  plugins.tasks = true;
});

const BASE = '/api/v1/campaigns/MC-1';

function open(world: World, write?: Parameters<typeof serveWorld>[1]) {
  serveWorld(world, write);
  return renderPage(() => <CampaignPage campaignKey="MC-1" search={{ tab: 'work' }} />);
}
const withCampaign = (over = {}, rest: Partial<World> = {}): World =>
  makeWorld({ campaign: makeCampaign('MC-1', { name: 'Dev-tool bloggers', ...over }), ...rest });
const asReader = (): void => {
  viewer.role = 'member';
  viewer.id = 'u-zed';
};

describe('Tasks section', () => {
  /** A task title in the section's own list: the page header also chips the campaign's tasks. */
  const inList = async (text: string) =>
    within(await screen.findByRole('list', { name: 'Campaign tasks' })).findByText(text);

  it('lists the rows with status, title chip, owner by name and due date', async () => {
    open(
      withCampaign(
        {},
        {
          tasks: [
            makeTask('T-1', 'Write the brief', {
              status: 'doing',
              owner: MARCUS,
              due_date: '2026-10-30',
            }),
            makeTask('T-2', 'Ship it', { status: 'done' }),
          ],
        },
      ),
    );
    const list = within(await screen.findByRole('list', { name: 'Campaign tasks' }));
    const rows = list.getAllByRole('listitem');
    expect(rows).toHaveLength(2);
    expect(
      within(rows[0] as HTMLElement).getByRole('img', { name: 'In progress' }),
    ).toBeInTheDocument();
    expect(within(rows[0] as HTMLElement).getByText('T-1 Write the brief')).toBeInTheDocument();
    expect(within(rows[0] as HTMLElement).getByText('Marcus Chen')).toBeInTheDocument();
    expect(within(rows[0] as HTMLElement).getByText('Oct 30')).toBeInTheDocument();
    expect(within(rows[1] as HTMLElement).getByRole('img', { name: 'Done' })).toBeInTheDocument();
    expect(list.queryByText('u-marcus')).toBeNull();
  });

  it('says there are no tasks yet', async () => {
    open(withCampaign());
    expect(await screen.findByText('No tasks yet.')).toBeInTheDocument();
  });

  it('adds a task for the campaign and shows it once the index has it (R2)', async () => {
    const world = withCampaign();
    open(world, (request) => {
      if (request.method !== 'POST' || request.path !== `${BASE}/tasks`) return undefined;
      const body = request.body as { title: string };
      world.tasks.push(makeTask('T-77', body.title));
      return { status: 201, body: { task_key: 'T-77' } };
    });
    const user = userEvent.setup();
    const input = await screen.findByRole('textbox', { name: 'New task for this campaign' });
    await user.type(input, 'Order stickers');
    await user.click(screen.getByRole('button', { name: 'Add task' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/tasks`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/tasks`)[0]?.body).toEqual({
      title: 'Order stickers',
      mode: 'create',
    });
    expect(await inList('T-77 Order stickers')).toBeInTheDocument();
    expect(input).toHaveValue('');
  });

  it('adds on Enter, and refuses an empty title without a request', async () => {
    open(withCampaign());
    const user = userEvent.setup();
    const input = await screen.findByRole('textbox', { name: 'New task for this campaign' });
    await user.click(screen.getByRole('button', { name: 'Add task' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Give the task a title.');
    expect(requestsTo('POST', `${BASE}/tasks`)).toHaveLength(0);
    await user.type(input, 'Book the venue{Enter}');
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/tasks`)).toHaveLength(1);
    });
  });

  it('accepts a suggested task and the row leaves the suggested state (R7)', async () => {
    const world = withCampaign(
      {},
      { tasks: [makeTask('T-9', 'Order stickers', { status: 'suggested' })] },
    );
    open(world, (request) => {
      if (request.method !== 'POST' || request.path !== '/api/v1/tasks/T-9:accept')
        return undefined;
      const row = world.tasks[0];
      if (row) row.status = 'todo';
      return { body: { key: 'T-9', status: 'todo' } };
    });
    const user = userEvent.setup();
    expect(await screen.findByText(/suggested, not yet accepted/)).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Accept Order stickers' }));
    await waitFor(() => {
      expect(requestsTo('POST', '/api/v1/tasks/T-9:accept')).toHaveLength(1);
    });
    expect(requestsTo('POST', '/api/v1/tasks/T-9:accept')[0]?.body).toEqual({ status: 'todo' });
    await waitFor(() => {
      expect(screen.queryByText(/suggested, not yet accepted/)).toBeNull();
    });
    expect(screen.queryByRole('button', { name: 'Accept Order stickers' })).toBeNull();
    expect(screen.getByRole('img', { name: 'To do' })).toBeInTheDocument();
  });

  it('opens the task peek from a suggested row', async () => {
    open(withCampaign({}, { tasks: [makeTask('T-9', 'Order stickers', { status: 'suggested' })] }));
    await userEvent
      .setup()
      .click(await screen.findByRole('button', { name: 'Open Order stickers' }));
    expect(peekOpen).toHaveBeenCalledWith('T-9');
  });

  it('offers no Accept, Open or Add task while Tasks is not enabled (PL7)', async () => {
    plugins.tasks = false;
    open(withCampaign({}, { tasks: [makeTask('T-9', 'Order stickers', { status: 'suggested' })] }));
    await screen.findByText(/suggested, not yet accepted/);
    expect(screen.queryByRole('button', { name: 'Accept Order stickers' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Open Order stickers' })).toBeNull();
    expect(screen.queryByRole('textbox', { name: 'New task for this campaign' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Add task' })).toBeNull();
    expect(requestsTo('POST', '/api/v1/tasks/T-9:accept')).toHaveLength(0);
  });

  it('shows the retained task rows as plain text, no chip or link, while Tasks is not enabled (PL7)', async () => {
    plugins.tasks = false;
    open(withCampaign({}, { tasks: [makeTask('T-9', 'Order stickers', { status: 'todo' })] }));
    const list = within(await screen.findByRole('list', { name: 'Campaign tasks' }));
    expect(list.getByText(/Order stickers/)).toBeInTheDocument();
    expect(list.queryByRole('link')).toBeNull();
    expect(document.querySelector('ul[aria-label="Campaign tasks"] [data-chip]')).toBeNull();
    expect(document.querySelector('ul[aria-label="Campaign tasks"] a[href*="T-9"]')).toBeNull();
  });

  it('keeps the task chip while Tasks is enabled', async () => {
    open(withCampaign({}, { tasks: [makeTask('T-9', 'Order stickers', { status: 'todo' })] }));
    const list = await screen.findByRole('list', { name: 'Campaign tasks' });
    expect(list.querySelector('[data-chip="T-9"]')).not.toBeNull();
  });

  it('a reader sees the tasks without Add or Accept, and can still open a suggestion', async () => {
    asReader();
    open(withCampaign({}, { tasks: [makeTask('T-9', 'Order stickers', { status: 'suggested' })] }));
    await screen.findByText(/suggested, not yet accepted/);
    expect(screen.queryByRole('textbox', { name: 'New task for this campaign' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Add task' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Accept Order stickers' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Open Order stickers' })).toBeInTheDocument();
  });

  it('refreshes the tasks when a task event fires on the realtime topic (R2)', async () => {
    const world = withCampaign({}, { tasks: [makeTask('T-1', 'First')] });
    const { client } = open(world);
    expect(await inList('T-1 First')).toBeInTheDocument();
    // The index filled behind our back: a consumer of the task events wrote a new row.
    world.tasks.push(makeTask('T-2', 'Second'));
    const tasksList = within(screen.getByRole('list', { name: 'Campaign tasks' }));
    expect(tasksList.queryByText('T-2 Second')).toBeNull();
    // The realtime `change` frame for collection:tasks refetches the watch list of the page.
    await client.invalidateQueries({ queryKey: listKey('campaigns', 'tasks', { watch: 'MC-1' }) });
    expect(await inList('T-2 Second')).toBeInTheDocument();
  });
});

describe('Remote changes of the campaign (R2)', () => {
  it('refreshes the links panel when the campaign topic fires', async () => {
    const world = withCampaign();
    const { client } = open(world);
    await screen.findByRole('region', { name: 'Tracked links' });
    expect(screen.queryByText('go.wrapt.example/mc-1-ad-d')).toBeNull();
    // Another person adds a link; the campaign's own topic (entity:MC-1) fires.
    world.links.push(makeLink('mc-1-ad-d'));
    world.campaign = { ...world.campaign, version: 2 };
    await client.invalidateQueries({ queryKey: entityKey('campaigns', 'MC-1') });
    expect(await screen.findByText('go.wrapt.example/mc-1-ad-d')).toBeInTheDocument();
  });

  it('refreshes the spend panel when the campaign topic fires', async () => {
    const world = withCampaign();
    serveWorld(world);
    const { client } = renderPage(() => (
      <CampaignPage campaignKey="MC-1" search={{ tab: 'overview' }} />
    ));
    expect(await screen.findByText('No spend entered')).toBeInTheDocument();
    world.spend.push(makeSpend('s-1', { amount_minor: 125000, currency: 'USD' }));
    await client.invalidateQueries({ queryKey: entityKey('campaigns', 'MC-1') });
    // The total shows in the burn line, the headline and the entry row.
    expect((await screen.findAllByText('$1,250')).length).toBeGreaterThan(0);
  });
});

describe('Tracked links', () => {
  const section = () => screen.findByRole('region', { name: 'Tracked links' });

  async function fill(user: ReturnType<typeof userEvent.setup>): Promise<void> {
    await user.type(
      await screen.findByLabelText('Destination URL'),
      'https://acme.example/pricing',
    );
    await user.type(screen.getByLabelText('Source'), 'LinkedIn');
    await user.type(screen.getByLabelText('Placement'), 'ad-d');
  }

  it('previews the URL as the server builds it, from the slug, source and medium', async () => {
    open(withCampaign());
    const user = userEvent.setup();
    const preview = await screen.findByRole('status', { name: 'URL preview' });
    expect(preview).toHaveTextContent('Enter a destination, source and medium to preview the URL.');
    await fill(user);
    await waitFor(() => {
      expect(preview).toHaveTextContent(
        'https://acme.example/pricing?utm_source=linkedin&utm_medium=social&utm_campaign=mc-1',
      );
    });
    const sent = requestsTo('POST', '/api/v1/campaigns:utm').at(-1)?.body;
    expect(sent).toEqual({
      destination_url: 'https://acme.example/pricing',
      slug: 'mc-1',
      source: 'linkedin',
      medium: 'social',
    });
  });

  it('creates the link, shows its warnings, and the table refreshes with its code', async () => {
    const world = withCampaign();
    open(world, (request) => {
      if (request.method !== 'POST' || request.path !== `${BASE}/links`) return undefined;
      const link = makeLink('mc-1-ad-d');
      world.links.push(link);
      return { status: 201, body: { ...link, warnings: ['campaigns.link_hosts_unset'] } };
    });
    const user = userEvent.setup();
    await fill(user);
    await user.selectOptions(screen.getByLabelText('Medium'), 'email');
    await user.type(screen.getByLabelText('Partner ref (optional)'), 'devblog');
    await user.click(screen.getByRole('button', { name: 'Create link' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/links`)).toHaveLength(1);
    });
    expect(requestsTo('POST', `${BASE}/links`)[0]?.body).toEqual({
      destination_url: 'https://acme.example/pricing',
      utm_source: 'linkedin',
      utm_medium: 'email',
      placement: 'ad-d',
      partner_ref: 'devblog',
    });
    const warnings = within(await screen.findByRole('list', { name: 'Link warnings' }));
    expect(
      warnings.getByText('No list of tracked domains is set, so this destination was not checked.'),
    ).toBeInTheDocument();
    const table = within(await section());
    expect(await table.findByText('go.wrapt.example/mc-1-ad-d')).toBeInTheDocument();
    expect(table.getByText('linkedin / social')).toBeInTheDocument();
  });

  it('shows the table headers of the mockup and the code as utm_content with a short link', async () => {
    open(withCampaign({}, { links: [makeLink('mc-1-ad-d')] }));
    const table = within(await section());
    expect(table.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Link',
      'Source / medium',
      'Code (utm_content) and short link',
      'Actions',
    ]);
    const row = within(
      await table
        .findByText('go.wrapt.example/mc-1-ad-d')
        .then((el) => el.closest('tr') as HTMLElement),
    );
    expect(row.getByText('mc-1-ad-d')).toBeInTheDocument();
  });

  it('says the slug is fixed at creation, then locked once a link exists', async () => {
    const world = withCampaign();
    open(world, (request) => {
      if (request.method !== 'POST' || request.path !== `${BASE}/links`) return undefined;
      const link = makeLink('mc-1-ad-d');
      world.links.push(link);
      return { status: 201, body: { ...link, warnings: [] } };
    });
    const user = userEvent.setup();
    const s = await section();
    await waitFor(() => {
      expect(s).toHaveTextContent('utm_campaign is the campaign slug mc-1 (fixed at creation)');
    });
    await fill(user);
    await user.click(screen.getByRole('button', { name: 'Create link' }));
    await waitFor(() => {
      expect(s).toHaveTextContent('(locked: a link exists)');
    });
  });

  it('refuses a destination that is not an http URL, sending nothing', async () => {
    open(withCampaign());
    const user = userEvent.setup();
    await user.type(await screen.findByLabelText('Destination URL'), 'acme.example/pricing');
    await user.type(screen.getByLabelText('Source'), 'linkedin');
    await user.click(screen.getByRole('button', { name: 'Create link' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Enter the destination as an http or https URL.',
    );
    expect(requestsTo('POST', `${BASE}/links`)).toHaveLength(0);
  });

  it('shows a refused code in words', async () => {
    open(withCampaign(), (r) =>
      r.method === 'POST' && r.path === `${BASE}/links`
        ? problem(409, 'campaigns.link_code_taken')
        : undefined,
    );
    const user = userEvent.setup();
    await fill(user);
    await user.click(screen.getByRole('button', { name: 'Create link' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('That link code is already taken.');
  });

  it('copies the full URL of a link', async () => {
    const link = makeLink('mc-1-ad-d');
    open(withCampaign({}, { links: [link] }));
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Copy link mc-1-ad-d' }));
    await waitFor(async () => {
      expect(await navigator.clipboard.readText()).toBe(link.url);
    });
    expect(notify).toHaveBeenCalledWith({ title: 'Link copied' });
  });

  it('archives a link and shows it as archived with no Archive button', async () => {
    const world = withCampaign({}, { links: [makeLink('mc-1-ad-d')] });
    open(world, (request) => {
      if (request.method !== 'POST' || !request.path.endsWith(':archive')) return undefined;
      const link = world.links[0];
      if (link) link.archived = true;
      return { body: link };
    });
    const user = userEvent.setup();
    await user.click(await screen.findByRole('button', { name: 'Archive link mc-1-ad-d' }));
    await waitFor(() => {
      expect(requestsTo('POST', `${BASE}/links/mc-1-ad-d:archive`)).toHaveLength(1);
    });
    expect(await screen.findByText(/archived/)).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Archive link mc-1-ad-d' })).toBeNull();
  });

  it('a reader sees the links and can copy, without the builder or Archive', async () => {
    asReader();
    open(withCampaign({}, { links: [makeLink('mc-1-ad-d')] }));
    expect(await screen.findByRole('button', { name: 'Copy link mc-1-ad-d' })).toBeInTheDocument();
    expect(screen.queryByRole('form', { name: 'New tracked link' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Archive link mc-1-ad-d' })).toBeNull();
  });
});

describe('Links and assets', () => {
  const links = [
    { url: 'https://docs.acme.example/brief', title: 'Campaign brief', kind: 'brief' as const },
    { url: 'https://figma.acme.example/ads', title: 'Ad creatives', kind: 'creative' as const },
  ];

  it('lists URL, title and kind', async () => {
    open(withCampaign({ links }));
    const list = within(await screen.findByRole('region', { name: 'Links and assets' }));
    expect(list.getByRole('link', { name: 'Campaign brief' })).toHaveAttribute(
      'href',
      links[0]?.url,
    );
    // The kind select below also has these names as options: look in the list only.
    const rows = within(list.getByRole('list'));
    expect(rows.getByText('Brief')).toBeInTheDocument();
    expect(rows.getByText('Creative')).toBeInTheDocument();
    expect(list.getByText(links[1]?.url ?? '')).toBeInTheDocument();
  });

  it('adds a link by patching the whole list with the version', async () => {
    open(withCampaign({ links }));
    const user = userEvent.setup();
    await user.type(
      await screen.findByLabelText('Link URL'),
      'https://landing.acme.example/pricing',
    );
    await user.type(screen.getByLabelText('Link title'), 'Pricing page');
    await user.selectOptions(screen.getByLabelText('Kind'), 'Landing page');
    await user.click(screen.getByRole('button', { name: 'Add link' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', BASE)).toHaveLength(1);
    });
    expect(requestsTo('PATCH', BASE)[0]?.body).toEqual({
      links: [
        ...links,
        {
          url: 'https://landing.acme.example/pricing',
          title: 'Pricing page',
          kind: 'landing_page',
        },
      ],
    });
  });

  it('removes a link by patching the list without it', async () => {
    open(withCampaign({ links }));
    await userEvent
      .setup()
      .click(await screen.findByRole('button', { name: 'Remove Campaign brief' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', BASE)).toHaveLength(1);
    });
    expect(requestsTo('PATCH', BASE)[0]?.body).toEqual({ links: [links[1]] });
  });

  it('refuses a URL that is not http, and hides the controls from a reader', async () => {
    open(withCampaign({ links }));
    const user = userEvent.setup();
    await user.type(await screen.findByLabelText('Link URL'), 'not a url');
    await user.click(screen.getByRole('button', { name: 'Add link' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Enter the link as an http or https URL.',
    );
    expect(requestsTo('PATCH', BASE)).toHaveLength(0);
    cleanup();
    asReader();
    open(withCampaign({ links }));
    await screen.findByRole('link', { name: 'Campaign brief' });
    expect(screen.queryByRole('button', { name: 'Remove Campaign brief' })).toBeNull();
    expect(screen.queryByLabelText('Link URL')).toBeNull();
  });
});
