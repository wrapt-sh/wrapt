import { screen, waitFor, within, type BoundFunctions, type queries } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it } from 'vitest';
import { addBurstFixtures } from '@/mocks/runner-servers';
import { mockRunners } from '@/mocks/runners';
import { open, server, setupThreadsWorld } from './harness';

/*
 * Temporary runners on Admin > Runners (OV5c; mockup `burst-runners.js`): the strip above the
 * table, the "Temporary" pill, the drawer's Server section and the Remove wording, and Add a
 * machine's "A temporary cloud runner". The mock world has none until `addBurstFixtures()`.
 */
setupThreadsWorld();
afterEach(() => {
  server.resetHandlers();
});

const PAGE = '/admin/threads.runners';
type Scope = BoundFunctions<typeof queries>;

const writes = (suffix: string) => mockRunners.writes.filter((w) => w.path.endsWith(suffix));
const strip = async () => within(await screen.findByRole('region', { name: 'Temporary runners' }));
const stripRow = (scope: Scope, name: string) =>
  within(scope.getByRole('row', { name: `${name}, temporary runner` }));
const dialogOf = async (name: string) => within(await screen.findByRole('dialog', { name }));
const rowValue = (section: Scope, label: string): string =>
  section.getByText(label, { selector: 'dt' }).nextElementSibling?.textContent ?? '';

describe('the Temporary runners strip', () => {
  it('is not there when no temporary runner exists', async () => {
    await open(PAGE);
    await screen.findByRole('row', { name: 'Open default' });
    expect(screen.queryByRole('region', { name: 'Temporary runners' })).toBeNull();
  });

  it('has one row for each live temporary runner, and none for the released or the removed', async () => {
    addBurstFixtures();
    await open(PAGE);
    const panel = await strip();
    const idle = stripRow(panel, 'burst-1');
    expect(idle.getByText('Idle for 3 h 12 min')).toBeVisible();
    expect(idle.getByText('About $0.43 so far')).toBeVisible();
    expect(idle.getByText('DigitalOcean ·', { exact: false })).toBeVisible();
    expect(idle.getByText('Running')).toBeVisible();
    expect(stripRow(panel, 'burst-2').getByText('Busy: 2 threads')).toBeVisible();
    expect(stripRow(panel, 'burst-2').getByText('About $0.13 so far')).toBeVisible();
    // Not paired yet: no runner profile to open, and under a cent.
    const unpaired = panel.getByText('burst-3').closest('tr');
    expect(unpaired).not.toBeNull();
    expect(within(unpaired as HTMLElement).getByText('Not paired yet')).toBeVisible();
    expect(within(unpaired as HTMLElement).getByText('Less than $0.01 so far')).toBeVisible();
    const aws = stripRow(panel, 'burst-aws-1');
    expect(aws.getByText('Idle for 55 min')).toBeVisible();
    expect(aws.getByText('The price is in your AWS account')).toBeVisible();
    expect(panel.queryByText('burst-rel-1')).toBeNull();
    expect(panel.queryByText('burst-old')).toBeNull();
    expect(panel.getByText('4 running')).toBeVisible();
    expect(
      panel.getByText(
        'Wrapt starts and removes nothing on its own. The cost is an estimate from the provider’s listed price; Wrapt never charges it.',
      ),
    ).toBeVisible();
  });

  it('opens the runner’s drawer from its row', async () => {
    addBurstFixtures();
    const user = userEvent.setup();
    await open(PAGE);
    await user.click(stripRow(await strip(), 'burst-1').getByText('burst-1'));
    expect(await screen.findByRole('dialog', { name: 'burst-1' })).toBeVisible();
  });

  it('puts a Temporary pill beside the name in the table and in the drawer', async () => {
    addBurstFixtures();
    const user = userEvent.setup();
    await open(PAGE);
    const row = within(await screen.findByRole('row', { name: 'Open burst-1' }));
    expect(row.getByText('Temporary')).toBeVisible();
    const permanent = within(await screen.findByRole('row', { name: 'Open do-build-1' }));
    expect(permanent.queryByText('Temporary')).toBeNull();
    await user.click(screen.getByRole('row', { name: 'Open burst-1' }));
    const drawer = within(await screen.findByRole('dialog', { name: 'burst-1' }));
    expect(drawer.getAllByText('Temporary').length).toBeGreaterThan(0);
  });

  it('puts the pill beside the name in the drawer body, not in its top bar, and shows the hourly price', async () => {
    addBurstFixtures();
    const user = userEvent.setup();
    await open(PAGE);
    await user.click(await screen.findByRole('row', { name: 'Open burst-1' }));
    const drawer = within(await screen.findByRole('dialog', { name: 'burst-1' }));
    // The drawer title is a heading too; the body heading comes after it.
    const heading = drawer.getAllByRole('heading', { name: 'burst-1' }).at(-1) as HTMLElement;
    expect(within(heading.parentElement as HTMLElement).getByText('Temporary')).toBeVisible();
    expect(drawer.getAllByText('Temporary')).toHaveLength(1);
    // The Size row and the cost line both name the hourly price.
    expect(drawer.getAllByText(/\$0\.071 an hour/).length).toBeGreaterThan(0);
    expect(drawer.queryByText(/a month/)).toBeNull();
  });
});

describe('Remove', () => {
  it('asks for the name, then removes the server at the provider and says the cost stops', async () => {
    addBurstFixtures();
    const user = userEvent.setup();
    await open(PAGE);
    await user.click((await strip()).getByRole('button', { name: 'Remove burst-1' }));
    const dialog = await dialogOf('Remove burst-1’s server?');
    expect(
      await dialog.findByText('About $0.43 so far. The cost stops when it is removed.'),
    ).toBeVisible();
    const button = dialog.getByRole('button', { name: 'Remove temporary runner' });
    expect(button).toBeDisabled();
    expect(dialog.queryByRole('button', { name: 'Destroy server' })).toBeNull();
    await user.type(await dialog.findByLabelText('Type burst-1 to confirm'), 'burst-1');
    expect(button).toBeEnabled();
    await user.click(button);
    expect(
      await screen.findByText('burst-1’s temporary runner is removed. The cost stops now.'),
    ).toBeVisible();
    expect(writes(':destroy')).toHaveLength(1);
    expect(writes(':destroy')[0]?.body).toEqual({ mode: 'provider' });
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Remove burst-1’s server?' })).toBeNull();
    });
  });

  it('keeps the retire wording where Wrapt cannot delete the server (AWS)', async () => {
    addBurstFixtures();
    const user = userEvent.setup();
    await open(PAGE);
    await user.click((await strip()).getByRole('button', { name: 'Remove burst-aws-1' }));
    const dialog = await dialogOf('Retire the runners on burst-aws-1’s server?');
    expect(
      await dialog.findByText('The price is in your AWS account. Wrapt does not know it.'),
    ).toBeVisible();
    expect(await dialog.findByRole('button', { name: 'Retire the runners' })).toBeVisible();
  });
});

describe('the drawer’s Server section', () => {
  const sectionOf = async (drawer: Scope) =>
    within(await drawer.findByRole('region', { name: 'Server' }));
  const openDrawer = async (name: string) => {
    addBurstFixtures();
    const user = userEvent.setup();
    await open(PAGE);
    await user.click(await screen.findByRole('row', { name: `Open ${name}` }));
    return { user, drawer: within(await screen.findByRole('dialog', { name })) };
  };

  it('shows idle time and the cost with its basis, and removes instead of destroying', async () => {
    const { drawer } = await openDrawer('burst-1');
    const section = await sectionOf(drawer);
    await section.findByText('Running');
    expect(rowValue(section, 'Idle')).toBe('For 3 h 12 min');
    expect(rowValue(section, 'Cost so far')).toMatch(
      /^About \$0\.43 so far, an estimate from DigitalOcean’s listed price of \$0\.071 an hour since 5 Dec, \d\d:\d\d$/,
    );
    expect(
      section.getByText(
        'Delete the server and retire its runner. Work kept on it is lost. The cost stops.',
      ),
    ).toBeVisible();
    expect(section.getByRole('button', { name: 'Remove temporary runner' })).toBeVisible();
    expect(section.queryByRole('button', { name: 'Destroy server' })).toBeNull();
  });

  it('shows the busy threads of a busy one', async () => {
    const { drawer } = await openDrawer('burst-2');
    const section = await sectionOf(drawer);
    await section.findByText('Running');
    expect(rowValue(section, 'Busy')).toBe('2 threads');
    expect(section.queryByText('Idle', { selector: 'dt' })).toBeNull();
  });

  it('says where the price is for AWS', async () => {
    const { drawer } = await openDrawer('burst-aws-1');
    const section = await sectionOf(drawer);
    await section.findByText('Running');
    expect(rowValue(section, 'Cost so far')).toBe(
      'The price is in your AWS account. Wrapt does not know it.',
    );
  });

  it('shows the final cost of a removed one and when it was removed', async () => {
    const { drawer } = await openDrawer('burst-old');
    const section = await sectionOf(drawer);
    expect(await section.findByText(/^Removed on 5 Dec by Maya Lind\.$/)).toBeVisible();
    expect(rowValue(section, 'Final cost')).toMatch(
      /^Final cost about \$0\.59, stopped when it was removed on 5 Dec\.$/,
    );
    expect(section.queryByRole('button', { name: 'Remove temporary runner' })).toBeNull();
  });

  it('says a released one still costs money', async () => {
    const { drawer } = await openDrawer('burst-rel-1');
    const section = await sectionOf(drawer);
    expect(await section.findByText(/Charges continue until the server is deleted/)).toBeVisible();
    expect(rowValue(section, 'Cost so far')).toMatch(
      /^At least \$0\.36, counted up to its release on 5 Dec, \d\d:\d\d\. Charges continue until the server is deleted at DigitalOcean, and Wrapt cannot see them stop\.$/,
    );
  });
});

describe('A temporary cloud runner', () => {
  const choicesDialog = async () => {
    const user = userEvent.setup();
    await open(PAGE);
    await user.click(await screen.findByRole('button', { name: 'Add a machine' }));
    return { user, choices: await dialogOf('Add a machine') };
  };
  const startDo = async () => {
    const { user, choices } = await choicesDialog();
    const card = choices.getByRole('radio', { name: 'A temporary cloud runner' });
    await waitFor(() => {
      expect(card).toBeEnabled();
    });
    await user.click(card);
    await user.click(choices.getByRole('button', { name: 'Continue' }));
    const provider = await dialogOf('Start a temporary runner');
    await user.click(provider.getByRole('button', { name: 'Continue' }));
    const form = await dialogOf('Start a temporary runner');
    await form.findByRole('option', { name: 'New York 3 (nyc3)' });
    return { user, form };
  };

  it('adds no top-level button: Add a machine stays the only one', async () => {
    await open(PAGE);
    await screen.findByRole('row', { name: 'Open default' });
    expect(screen.getAllByRole('button', { name: 'Add a machine' })).toHaveLength(1);
    expect(screen.queryByRole('button', { name: /temporary/i })).toBeNull();
  });

  it('asks DigitalOcean or AWS, and says it costs money until removed', async () => {
    const { user, choices } = await choicesDialog();
    const card = choices.getByRole('radio', { name: 'A temporary cloud runner' });
    await waitFor(() => {
      expect(card).toBeEnabled();
    });
    await user.click(card);
    await user.click(choices.getByRole('button', { name: 'Continue' }));
    const provider = await dialogOf('Start a temporary runner');
    const radios = provider.getAllByRole('radio');
    expect(radios).toHaveLength(2);
    expect(provider.getByRole('radio', { name: 'DigitalOcean' })).toBeChecked();
    expect(provider.getByRole('radio', { name: 'AWS' })).not.toBeChecked();
    expect(
      provider.getByText(
        'A temporary runner keeps costing money until you remove it. Wrapt never removes it for you.',
      ),
    ).toBeVisible();
    await user.click(provider.getByRole('button', { name: 'Back' }));
    const again = await dialogOf('Add a machine');
    expect(again.getByRole('radio', { name: 'A temporary cloud runner' })).toBeChecked();
  });

  it('offers neither provider, with the server’s reason, when Wrapt cannot create servers', async () => {
    mockRunners.cloudAvailability = 'no_address';
    const { choices } = await choicesDialog();
    await waitFor(() => {
      expect(choices.getByRole('radio', { name: 'A temporary cloud runner' })).toBeDisabled();
    });
  });

  it('creates it with burst: true and the next free burst-N as its name', async () => {
    addBurstFixtures();
    const { user, form } = await startDo();
    // The runners and the servers Wrapt knows are read first: burst-3 has a server but no runner yet.
    await waitFor(() => {
      expect(form.getByLabelText('Name')).toHaveAttribute('placeholder', 'burst-4');
    });
    expect(
      form.getByText('DigitalOcean: Wrapt creates the server and installs the runner on it.'),
    ).toBeVisible();
    expect(
      form.getByText(
        'A temporary runner keeps costing money until you remove it. Wrapt never removes it for you.',
      ),
    ).toBeVisible();
    await user.click(form.getByRole('button', { name: 'Create server' }));
    await waitFor(() => {
      expect(writes('/runner-servers')).toHaveLength(1);
    });
    expect(writes('/runner-servers')[0]?.body).toMatchObject({
      provider: 'digitalocean',
      name: 'burst-4',
      burst: true,
    });
  });

  it('starts at burst-1 when there is none, and keeps a name the person typed', async () => {
    const { user, form } = await startDo();
    expect(form.getByLabelText('Name')).toHaveAttribute('placeholder', 'burst-1');
    await user.type(form.getByLabelText('Name'), 'extra-capacity');
    await user.click(form.getByRole('button', { name: 'Create server' }));
    await waitFor(() => {
      expect(writes('/runner-servers')).toHaveLength(1);
    });
    expect(writes('/runner-servers')[0]?.body).toMatchObject({
      name: 'extra-capacity',
      burst: true,
    });
  });
});
