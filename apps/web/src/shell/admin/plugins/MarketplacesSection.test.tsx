import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within, type BoundFunctions } from '@testing-library/react';
import type { queries } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { unwrap } from '@wrapt/api-client/query';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { takeNotifications } from '@/data/notify';
import { setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import {
  holdMockMarketplace,
  keepOnlyTheOfficialMarketplace,
  MOCK_FINGERPRINTS,
  mockInstallPlan,
  queueMockMarketplaceRefusal,
  resetMockMarketplaces,
  setMockKeysChanged,
  setMockMarketplacePluginState,
  setMockOfficial,
  widenMockPlugin,
} from '@/mocks/marketplaces';
import { resetMockPlugins } from '@/mocks/plugins';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { installPlugin, planInstall } from '@/shell/admin/plugins/marketplaces-api';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';

const server = setupServer(...handlers);
let signed: MockSignedIn;
interface Seen {
  method: string;
  path: string;
  headers: Headers;
  body: string;
}
const seen: Seen[] = [];
const count = (method: string, path: string) =>
  seen.filter((r) => r.method === method && r.path === path).length;
const bodyOf = (method: string, path: string): Record<string, unknown> => {
  const found = seen.find((r) => r.method === method && r.path === path);
  return found && found.body !== '' ? (JSON.parse(found.body) as Record<string, unknown>) : {};
};

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  resetMockPlugins();
  resetMockMarketplaces();
  signed = signInMock(0);
  seen.length = 0;
  takeNotifications();
  maintenanceStore.getState().setMaintenance({ read_only: false });
  onlineManager.setOnline(true);
  server.events.on('request:start', ({ request }) => {
    const { pathname } = new URL(request.url);
    if (!pathname.startsWith('/api/v1/plugins') && !pathname.startsWith('/api/v1/marketplaces'))
      return;
    void request
      .clone()
      .text()
      .then((body) => {
        seen.push({ method: request.method, path: pathname, headers: request.headers, body });
      });
  });
});
afterEach(() => {
  server.resetHandlers();
  server.events.removeAllListeners();
  endMockSession();
  setDataLayer(undefined);
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
});

const mount = () => renderShell('/admin/plugins', { role: 'admin', api: signed.api });
type User = ReturnType<typeof userEvent.setup>;
type Scope = BoundFunctions<typeof queries>;

async function openMarketplaces(user: User) {
  await mount();
  await screen.findByRole('table', { name: 'Plugins' });
  await user.click(screen.getByRole('button', { name: 'Marketplaces' }));
  return within(await screen.findByRole('table', { name: 'Marketplaces' }));
}
const rowOf = (scope: Scope, text: string) =>
  within((scope.getAllByText(text)[0] as HTMLElement).closest('tr') as HTMLElement);

async function openMarketplace(user: User, name: string) {
  const list = await openMarketplaces(user);
  await user.click(list.getAllByText(name)[0] as HTMLElement);
  return within(await screen.findByRole('region', { name: `${name} marketplace` }));
}
async function openInstall(user: User, marketplace: string, pluginId: string) {
  const detail = await openMarketplace(user, marketplace);
  const row = rowOf(detail, pluginId);
  await user.click(row.getByRole('button', { name: /^(Install|Update to .*)$/ }));
  return within(await screen.findByRole('dialog', { name: /^(Install|Update) / }));
}

describe('Admin › Plugins › Marketplaces: a build without the official keys', () => {
  const LATER = 'Plugins from Wrapt come with a later version.';
  beforeEach(() => {
    setMockOfficial('no_keys');
  });

  it('says that plugins come later, and offers nothing that cannot work', async () => {
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    const official = rowOf(list, 'Wrapt');
    expect(official.getByText('https://github.com/wrapt-sh/marketplace')).toBeVisible();
    expect(official.getByText('Not in use')).toBeVisible();
    expect(official.queryByRole('button')).toBeNull();
    expect(screen.getByText(LATER)).toBeVisible();
    expect(screen.getByText(/You do not have to do anything\./)).toBeVisible();
    expect(screen.getByRole('button', { name: 'Add marketplace' })).toBeEnabled();
  });

  it('says it once when the marketplace is opened, and asks the server for nothing', async () => {
    const user = userEvent.setup();
    const detail = await openMarketplace(user, 'Wrapt');
    expect(detail.getByText(LATER)).toBeVisible();
    expect(screen.getAllByText(LATER)).toHaveLength(1);
    expect(detail.queryByRole('table')).toBeNull();
    expect(detail.queryByText(/0 plugins/)).toBeNull();
    expect(count('GET', '/api/v1/marketplaces/wrapt-official/plugins')).toBe(0);
    expect(count('GET', '/api/v1/marketplaces/wrapt-official/pending-builds')).toBe(0);
  });

  it('does not invite to choose a marketplace while there is none to choose', async () => {
    keepOnlyTheOfficialMarketplace();
    const user = userEvent.setup();
    await openMarketplaces(user);
    expect(screen.getByText(LATER)).toBeVisible();
    expect(screen.queryByText(/Choose a marketplace to see its plugins/)).toBeNull();
    // There is nothing to look for either.
    expect(screen.queryByRole('checkbox')).toBeNull();
    expect(screen.getByText('1 marketplace')).toBeVisible();
  });

  it('says what to do when another marketplace has its id', async () => {
    setMockOfficial('id_taken');
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    expect(
      screen.getByText('The official marketplace cannot be used on this server.'),
    ).toBeVisible();
    expect(screen.queryByText(LATER)).toBeNull();
    expect(rowOf(list, 'Wrapt').queryByRole('button')).toBeNull();
  });
});

const setDailyCheck = (on: boolean) => {
  const found = mockState.system.settings.find((s) => s.key === 'plugins.check_updates');
  if (found) found.effective = on;
};

describe('Admin › Plugins › Marketplaces: the official marketplace', () => {
  const REFRESH = '/api/v1/marketplaces/wrapt-official:refresh';
  it('is official, shows its last check, can be refreshed and not removed', async () => {
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    const row = rowOf(list, 'Wrapt');
    expect(row.getByText('Official')).toBeVisible();
    expect(row.getByText('https://github.com/wrapt-sh/marketplace')).toBeVisible();
    expect(row.getByRole('button', { name: 'Refresh' })).toBeEnabled();
    expect(row.queryByRole('button', { name: 'Remove' })).toBeNull();
    // It was read before, so the page does not read it again by itself.
    expect(count('POST', REFRESH)).toBe(0);
  });

  it('offers for each plugin what can be done with it', async () => {
    const user = userEvent.setup();
    const detail = await openMarketplace(user, 'Wrapt');
    expect(await detail.findByText('5 plugins · list 12 · index at e07b1c5 · Wrapt')).toBeVisible();
    const tasks = rowOf(detail, 'tasks');
    expect(tasks.getByText('Part of this build')).toBeVisible();
    expect(tasks.queryByRole('button')).toBeNull();
    const ledger = rowOf(detail, 'ledger');
    expect(ledger.getByText('The publisher withdrew 0.1.0')).toBeVisible();
    expect(ledger.getByText('0.3.0 needs a newer Wrapt')).toBeVisible();
    expect(ledger.getByRole('button', { name: 'Update to 0.2.0' })).toBeEnabled();
    const surveys = rowOf(detail, 'survey-forms');
    expect(surveys.getByText('Up to date')).toBeVisible();
    expect(surveys.queryByRole('button')).toBeNull();
    const bookings = rowOf(detail, 'bookings');
    expect(bookings.getByRole('button', { name: 'Install' })).toBeEnabled();
    expect(bookings.getByText(/· program$/)).toBeVisible();
    expect(detail.getByText(/^Not shown, because they need a newer Wrapt:/)).toHaveTextContent(
      'floor-plans',
    );
  });

  it('installs and updates a test version that somebody chose, and chooses none itself', async () => {
    const user = userEvent.setup();
    const detail = await openMarketplace(user, 'Wrapt');
    const choose = async (title: string, version: string) => {
      const row = rowOf(detail, 'stocktaking');
      expect(row.getByText('Only test versions so far')).toBeVisible();
      await user.click(row.getByRole('button', { name: 'Choose a version' }));
      const drawer = within(await screen.findByRole('dialog', { name: title }));
      const list = drawer.getByRole('combobox', { name: 'Version' });
      expect(list).toHaveDisplayValue('Choose a version');
      const plans = count('POST', '/api/v1/plugins:plan');
      await user.selectOptions(list, version);
      await drawer.findByRole('region', { name: 'Pinned source' });
      // Nothing was asked about a version that nobody chose.
      expect(count('POST', '/api/v1/plugins:plan')).toBe(plans + 1);
      return drawer;
    };
    const first = await choose('Install Stocktaking', '0.1.0-rc.1');
    await user.click(first.getByRole('checkbox', { name: 'I reviewed these permissions' }));
    await user.click(first.getByRole('button', { name: 'Install 0.1.0-rc.1' }));
    expect(await screen.findByText('Stocktaking 0.1.0-rc.1 is installed')).toBeVisible();

    const next = await choose('Update Stocktaking', '0.1.0-rc.2');
    await user.click(next.getByRole('button', { name: 'Update to 0.1.0-rc.2' }));
    expect(await screen.findByText('Stocktaking 0.1.0-rc.2 is updated')).toBeVisible();
    expect(bodyOf('POST', '/api/v1/plugins/stocktaking:upgrade')).toMatchObject({
      version: '0.1.0-rc.2',
    });
    expect(await rowOf(detail, 'stocktaking').findByText('Up to date')).toBeVisible();
  });

  it('is read once by itself when nobody read it yet', async () => {
    setMockOfficial('unread');
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    await waitFor(() => {
      expect(rowOf(list, 'Wrapt').getByText('5')).toBeVisible();
    });
    expect(count('POST', REFRESH)).toBe(1);
  });

  it('is not read by itself when the daily check is off', async () => {
    setMockOfficial('unread');
    setDailyCheck(false);
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    expect(
      await screen.findByRole('checkbox', { name: 'Look for new versions once a day' }),
    ).not.toBeChecked();
    expect(rowOf(list, 'Wrapt').getByText('Not read yet')).toBeVisible();
    await user.click(list.getByText('Wrapt'));
    const detail = within(await screen.findByRole('region', { name: 'Wrapt marketplace' }));
    expect(detail.getByText(/This marketplace was not read yet\./)).toBeVisible();
    expect(detail.queryByRole('table')).toBeNull();
    expect(count('POST', REFRESH)).toBe(0);
  });

  it('does not try again by itself when the first read failed', async () => {
    setMockOfficial('unread');
    queueMockMarketplaceRefusal('refresh', 'index_signature_invalid');
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    await waitFor(() => {
      expect(count('POST', REFRESH)).toBe(1);
    });
    expect(await rowOf(list, 'Wrapt').findByText('Not read yet')).toBeVisible();
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(count('POST', REFRESH)).toBe(1);
  });

  it('keeps the list when the last check failed, and says why and from when it is', async () => {
    setMockOfficial('older');
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    const row = rowOf(list, 'Wrapt');
    expect(row.getByText('Last check failed')).toBeVisible();
    expect(row.getByText(/^List from /)).toBeVisible();
    await user.click(row.getByText('Wrapt'));
    const detail = within(await screen.findByRole('region', { name: 'Wrapt marketplace' }));
    expect(detail.getByText('This list is older than the one Wrapt already has.')).toBeVisible();
    expect(detail.getByText(/It has the number 11, and Wrapt has number 12\./)).toBeVisible();
    expect(await detail.findByRole('button', { name: 'Install' })).toBeEnabled();
  });

  it('switches the daily check off and on, and says what it contacts', async () => {
    const user = userEvent.setup();
    await openMarketplaces(user);
    const box = await screen.findByRole('checkbox', { name: 'Look for new versions once a day' });
    expect(box).toBeChecked();
    expect(screen.getByText(/reads the list of each marketplace above/)).toBeVisible();
    await user.click(box);
    await waitFor(() => {
      expect(box).not.toBeChecked();
    });
    await user.click(box);
    await waitFor(() => {
      expect(box).toBeChecked();
    });
  });
});

describe('Admin › Plugins › Marketplaces: the tab', () => {
  it('asks for nothing marketplace-related while the Installed tab is open', async () => {
    await mount();
    await screen.findByRole('table', { name: 'Plugins' });
    expect(screen.getByRole('button', { name: 'Installed 18' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(screen.getByRole('button', { name: 'Marketplaces' })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(seen.filter((r) => r.path.startsWith('/api/v1/marketplaces'))).toEqual([]);
    expect(count('POST', '/api/v1/plugins:plan')).toBe(0);
  });

  it('lists the four marketplaces with their trust chips and counts', async () => {
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    expect(screen.getByRole('button', { name: 'Marketplaces 4' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(screen.getByText('4 marketplaces')).toBeVisible();
    expect(rowOf(list, 'Wrapt').getByText('Official')).toBeVisible();
    const acme = rowOf(list, 'Acme plugins');
    expect(acme.getByText('Signed')).toBeVisible();
    expect(acme.getByText('https://git.plugins.example/acme-plugins @ main')).toBeVisible();
    expect(acme.getByRole('button', { name: 'Refresh' })).toBeEnabled();
    expect(rowOf(list, 'Community misc').getByText('Unsigned')).toBeVisible();
    expect(rowOf(list, 'My marketplace').getByText('Local')).toBeVisible();
  });

  it('goes back to Installed', async () => {
    const user = userEvent.setup();
    await openMarketplaces(user);
    await user.click(screen.getByRole('button', { name: 'Installed 18' }));
    expect(await screen.findByRole('table', { name: 'Plugins' })).toBeVisible();
  });

  it('shows the plugins of a marketplace with their versions and what is installed', async () => {
    const user = userEvent.setup();
    const detail = await openMarketplace(user, 'Acme plugins');
    expect(detail.getByText('4 plugins · index at 4be91c0 · Acme Plugins Co.')).toBeVisible();
    const digest = rowOf(detail, 'acme.sales-digest');
    // The name leads and the id sits under it in mono.
    expect(digest.getByText('Sales digest pack')).toBeVisible();
    expect(digest.getByText('acme.sales-digest')).toHaveClass('font-mono');
    // The installed version and the version's own tag.
    expect(digest.getAllByText('1.0.0')).toHaveLength(2);
    expect(digest.getByText('1.3.0 · incompatible')).toBeVisible();
    expect(digest.getByText('1.0.1 · withdrawn')).toBeVisible();
    expect(digest.getByRole('button', { name: 'Update to 1.1.0' })).toBeEnabled();
    const ledger = rowOf(detail, 'acme.dark-ledger');
    expect(await ledger.findByText('Not installed')).toBeVisible();
    expect(ledger.getByRole('button', { name: 'Install' })).toBeEnabled();
    await user.click(detail.getByRole('button', { name: /All marketplaces/ }));
    expect(screen.queryByRole('region', { name: 'Acme plugins marketplace' })).toBeNull();
  });
});

describe('Admin › Plugins › Marketplaces: add', () => {
  async function openAdd(user: User) {
    await openMarketplaces(user);
    await user.click(screen.getByRole('button', { name: 'Add marketplace' }));
    return within(await screen.findByRole('dialog', { name: 'Add marketplace' }));
  }

  it('previews a signed index, and adds it once the fingerprints are approved', async () => {
    const user = userEvent.setup();
    const dialog = await openAdd(user);
    expect(dialog.getByRole('button', { name: 'Preview' })).toBeDisabled();
    await user.type(dialog.getByLabelText('Git URL'), 'https://git.plugins.example/new-market');
    await user.type(dialog.getByLabelText('Ref (optional)'), 'main');
    await user.click(dialog.getByRole('button', { name: 'Preview' }));
    const preview = within(await dialog.findByRole('region', { name: 'Preview' }));
    expect(preview.getByText('New Market')).toBeVisible();
    expect(preview.getByText('Yes, by the keys below')).toBeVisible();
    expect(preview.getByText(MOCK_FINGERPRINTS.a)).toBeVisible();
    expect(count('POST', '/api/v1/marketplaces')).toBe(0);
    const add = dialog.getByRole('button', { name: 'Add marketplace' });
    expect(add).toBeDisabled();
    await user.click(dialog.getByRole('checkbox', { name: 'I verified these fingerprints' }));
    await user.click(add);
    await waitFor(() => {
      expect(count('POST', '/api/v1/marketplaces')).toBe(1);
    });
    expect(bodyOf('POST', '/api/v1/marketplaces')).toEqual({
      url: 'https://git.plugins.example/new-market',
      ref_name: 'main',
      approved_fingerprints: [MOCK_FINGERPRINTS.a],
    });
    expect(
      seen
        .find((r) => r.method === 'POST' && r.path === '/api/v1/marketplaces')
        ?.headers.get('Idempotency-Key'),
    ).toBeTruthy();
    expect(await screen.findByText('New Market added')).toBeVisible();
    const list = within(await screen.findByRole('table', { name: 'Marketplaces' }));
    expect(rowOf(list, 'New Market').getByText('Signed')).toBeVisible();
  });

  it('accepts an unsigned index only after a warning and a tick', async () => {
    const user = userEvent.setup();
    const dialog = await openAdd(user);
    await user.type(dialog.getByLabelText('Git URL'), 'https://git.plugins.example/misc-unsigned');
    await user.click(dialog.getByRole('button', { name: 'Preview' }));
    expect(await dialog.findByText('This index lists no signing keys.')).toBeVisible();
    expect(dialog.getByText('No')).toBeVisible();
    const add = dialog.getByRole('button', { name: 'Add marketplace' });
    expect(add).toBeDisabled();
    await user.click(
      dialog.getByRole('checkbox', {
        name: 'Accept unsigned: versions are pinned by commit and hash only',
      }),
    );
    await user.click(add);
    await waitFor(() => {
      expect(count('POST', '/api/v1/marketplaces')).toBe(1);
    });
    expect(bodyOf('POST', '/api/v1/marketplaces')).toEqual({
      url: 'https://git.plugins.example/misc-unsigned',
      accept_unsigned: true,
    });
    const list = within(await screen.findByRole('table', { name: 'Marketplaces' }));
    expect(rowOf(list, 'Misc Unsigned').getByText('Unsigned')).toBeVisible();
  });

  it('goes Back to the form from a preview', async () => {
    const user = userEvent.setup();
    const dialog = await openAdd(user);
    await user.type(dialog.getByLabelText('Git URL'), 'https://git.plugins.example/new-market');
    await user.click(dialog.getByRole('button', { name: 'Preview' }));
    await dialog.findByRole('region', { name: 'Preview' });
    expect(dialog.getByLabelText('Git URL')).toBeDisabled();
    await user.click(dialog.getByRole('button', { name: 'Back' }));
    expect(dialog.getByLabelText('Git URL')).toBeEnabled();
    expect(dialog.queryByRole('region', { name: 'Preview' })).toBeNull();
  });

  it.each([
    ['file:///srv/local', 'This source is not allowed.', 'source_not_allowed'],
    ['https://git.plugins.example/missing', 'No marketplace index found.', 'index_missing'],
    [
      'https://git.plugins.example/bad-signature',
      'The index signature does not verify.',
      'index_signature_invalid',
    ],
    ['https://git.plugins.example/offline', 'The repository could not be reached.', 'fetch_failed'],
  ])('shows the refusal of a preview: %s', async (url, title, code) => {
    const user = userEvent.setup();
    const dialog = await openAdd(user);
    await user.type(dialog.getByLabelText('Git URL'), url);
    await user.click(dialog.getByRole('button', { name: 'Preview' }));
    const alert = await dialog.findByRole('alert', {}, { timeout: 5000 });
    expect(alert).toHaveTextContent(title);
    expect(alert).toHaveTextContent(code);
    expect(dialog.queryByRole('region', { name: 'Preview' })).toBeNull();
  });

  it('shows marketplace_keys_not_approved at Add and un-ticks the approval', async () => {
    const user = userEvent.setup();
    const dialog = await openAdd(user);
    await user.type(dialog.getByLabelText('Git URL'), 'https://git.plugins.example/new-market');
    await user.click(dialog.getByRole('button', { name: 'Preview' }));
    await dialog.findByRole('region', { name: 'Preview' });
    queueMockMarketplaceRefusal('add', 'marketplace_keys_not_approved', {
      fingerprints: [MOCK_FINGERPRINTS.a],
    });
    const tick = dialog.getByRole('checkbox', { name: 'I verified these fingerprints' });
    await user.click(tick);
    await user.click(dialog.getByRole('button', { name: 'Add marketplace' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(
      'The approved fingerprints do not match.',
    );
    expect(tick).not.toBeChecked();
    expect(dialog.getByRole('button', { name: 'Add marketplace' })).toBeDisabled();
  });

  it('shows marketplace_id_taken', async () => {
    const user = userEvent.setup();
    const dialog = await openAdd(user);
    await user.type(dialog.getByLabelText('Git URL'), 'https://other.example/acme-plugins');
    await user.click(dialog.getByRole('button', { name: 'Preview' }));
    await dialog.findByRole('region', { name: 'Preview' });
    await user.click(dialog.getByRole('checkbox', { name: 'I verified these fingerprints' }));
    await user.click(dialog.getByRole('button', { name: 'Add marketplace' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(
      'That marketplace id is already added.',
    );
  });
});

describe('Admin › Plugins › Marketplaces: refresh and remove', () => {
  async function openRefresh(user: User, name: string) {
    const list = await openMarketplaces(user);
    await user.click(rowOf(list, name).getByRole('button', { name: 'Refresh' }));
    return within(await screen.findByRole('dialog', { name: `Refresh ${name}` }));
  }

  it('says for the official marketplace which keys are used', async () => {
    const dialog = await openRefresh(userEvent.setup(), 'Wrapt');
    expect(dialog.getByText(/checks it with the keys that are part of Wrapt\./)).toBeVisible();
  });

  it('says the same before the official marketplace was ever read', async () => {
    setMockOfficial('unread');
    setDailyCheck(false);
    const dialog = await openRefresh(userEvent.setup(), 'Wrapt');
    expect(dialog.getByText(/checks it with the keys that are part of Wrapt\./)).toBeVisible();
    expect(dialog.queryByText(/unsigned/)).toBeNull();
  });

  it('refreshes with an empty body', async () => {
    const user = userEvent.setup();
    const dialog = await openRefresh(user, 'Acme plugins');
    expect(
      dialog.getByText(/Refresh re-reads the index and checks it with the stored keys\./),
    ).toBeVisible();
    await user.click(dialog.getByRole('button', { name: 'Refresh' }));
    await waitFor(() => {
      expect(count('POST', '/api/v1/marketplaces/acme-plugins:refresh')).toBe(1);
    });
    expect(bodyOf('POST', '/api/v1/marketplaces/acme-plugins:refresh')).toEqual({});
    expect(await screen.findByText('Acme plugins refreshed')).toBeVisible();
    expect(screen.queryByRole('dialog', { name: 'Refresh Acme plugins' })).toBeNull();
  });

  it('says an unsigned marketplace is checked by commits and hashes only', async () => {
    const user = userEvent.setup();
    const dialog = await openRefresh(user, 'Community misc');
    expect(
      dialog.getByText(/This marketplace is unsigned, so only commits and hashes/),
    ).toBeVisible();
  });

  it('shows the new fingerprints when the signing keys changed and applies them once approved', async () => {
    setMockKeysChanged('acme-plugins', [MOCK_FINGERPRINTS.b, MOCK_FINGERPRINTS.c]);
    const user = userEvent.setup();
    const dialog = await openRefresh(user, 'Acme plugins');
    await user.click(dialog.getByRole('button', { name: 'Refresh' }));
    expect(await dialog.findByText('The signing keys changed.')).toBeVisible();
    expect(dialog.getByText('Currently approved')).toBeVisible();
    expect(dialog.getByText(MOCK_FINGERPRINTS.a)).toBeVisible();
    expect(dialog.getByText('New fingerprints')).toBeVisible();
    expect(dialog.getByText(MOCK_FINGERPRINTS.b)).toBeVisible();
    expect(dialog.getByText(MOCK_FINGERPRINTS.c)).toBeVisible();
    const approve = dialog.getByRole('button', { name: 'Approve and refresh' });
    expect(approve).toBeDisabled();
    expect(count('POST', '/api/v1/marketplaces/acme-plugins:refresh')).toBe(1);
    await user.click(dialog.getByRole('checkbox', { name: 'I verified these fingerprints' }));
    await user.click(approve);
    await waitFor(() => {
      expect(count('POST', '/api/v1/marketplaces/acme-plugins:refresh')).toBe(2);
    });
    const second = seen.filter(
      (r) => r.method === 'POST' && r.path === '/api/v1/marketplaces/acme-plugins:refresh',
    )[1];
    expect(JSON.parse(second?.body ?? '{}')).toEqual({
      approved_fingerprints: [MOCK_FINGERPRINTS.b, MOCK_FINGERPRINTS.c],
    });
    expect(await screen.findByText('Acme plugins refreshed with the new keys')).toBeVisible();
  });

  it.each([
    ['index_signature_invalid', 'The index signature does not verify.'],
    ['index_signature_missing', 'The index lost its signature.'],
  ])('shows the refusal %s in the dialog', async (code, title) => {
    const user = userEvent.setup();
    const dialog = await openRefresh(user, 'Acme plugins');
    queueMockMarketplaceRefusal('refresh', code);
    await user.click(dialog.getByRole('button', { name: 'Refresh' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(title);
  });

  it('removes a marketplace after asking', async () => {
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    await user.click(rowOf(list, 'Community misc').getByRole('button', { name: 'Remove' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Remove Community misc?' }));
    expect(
      await dialog.findByText(
        'Its plugin list and approved keys are forgotten. You can add it again later.',
      ),
    ).toBeVisible();
    expect(count('GET', '/api/v1/marketplaces/community-misc/usage')).toBe(1);
    expect(count('POST', '/api/v1/marketplaces/community-misc:remove')).toBe(0);
    await waitFor(() => {
      expect(dialog.getByRole('button', { name: 'Remove' })).toBeEnabled();
    });
    await user.click(dialog.getByRole('button', { name: 'Remove' }));
    await waitFor(() => {
      expect(count('POST', '/api/v1/marketplaces/community-misc:remove')).toBe(1);
    });
    expect(await screen.findByText('Marketplace removed')).toBeVisible();
    await waitFor(() => {
      expect(screen.queryByText('Community misc')).toBeNull();
    });
  });

  it('names the plugins that block a removal before any confirm, and keeps Remove off', async () => {
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    await user.click(rowOf(list, 'Acme plugins').getByRole('button', { name: 'Remove' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Remove Acme plugins?' }));
    const alert = await dialog.findByRole('alert');
    expect(alert).toHaveTextContent('This marketplace cannot be removed yet.');
    expect(alert).toHaveTextContent('Remove each plugin, then purge it.');
    expect(alert).toHaveTextContent('only a purged plugin stops blocking');
    // The plugin is named, never shown as its bare id, with its state beside it.
    const blocker = dialog.getByText('Sales digest pack').closest('div') as HTMLElement;
    expect(within(blocker).getByText('enabled')).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Remove' })).toBeDisabled();
    expect(count('GET', '/api/v1/marketplaces/acme-plugins/usage')).toBe(1);
    expect(count('POST', '/api/v1/marketplaces/acme-plugins:remove')).toBe(0);
    await user.click(dialog.getByRole('button', { name: 'Remove' }));
    expect(count('POST', '/api/v1/marketplaces/acme-plugins:remove')).toBe(0);
  });

  it('shows a plugin in maintenance as still blocking', async () => {
    setMockMarketplacePluginState('acme.sales-digest', 'maintenance');
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    await user.click(rowOf(list, 'Acme plugins').getByRole('button', { name: 'Remove' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Remove Acme plugins?' }));
    expect(await dialog.findByText('maintenance')).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Remove' })).toBeDisabled();
  });

  it('keeps Remove off while the usage loads', async () => {
    const release = holdMockMarketplace('usage');
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    await user.click(rowOf(list, 'Community misc').getByRole('button', { name: 'Remove' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Remove Community misc?' }));
    expect(dialog.getByText('Checking what still uses this marketplace.')).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Remove' })).toBeDisabled();
    release();
    await waitFor(() => {
      expect(dialog.getByRole('button', { name: 'Remove' })).toBeEnabled();
    });
  });

  it('keeps Remove off when the usage cannot be read, and offers a retry', async () => {
    queueMockMarketplaceRefusal('usage', 'conflict');
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    await user.click(rowOf(list, 'Community misc').getByRole('button', { name: 'Remove' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Remove Community misc?' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(
      'We could not check what uses this marketplace.',
    );
    expect(dialog.getByRole('button', { name: 'Remove' })).toBeDisabled();
    await user.click(dialog.getByRole('button', { name: 'Retry' }));
    await waitFor(() => {
      expect(dialog.getByRole('button', { name: 'Remove' })).toBeEnabled();
    });
    expect(count('GET', '/api/v1/marketplaces/community-misc/usage')).toBe(2);
  });

  it('keeps Remove off when a later usage check fails, though the old answer allowed it', async () => {
    const user = userEvent.setup();
    const view = await mount();
    await screen.findByRole('table', { name: 'Plugins' });
    await user.click(screen.getByRole('button', { name: 'Marketplaces' }));
    const list = within(await screen.findByRole('table', { name: 'Marketplaces' }));
    await user.click(rowOf(list, 'Community misc').getByRole('button', { name: 'Remove' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Remove Community misc?' }));
    await waitFor(() => {
      expect(dialog.getByRole('button', { name: 'Remove' })).toBeEnabled();
    });
    queueMockMarketplaceRefusal('usage', 'conflict');
    await view.queryClient.refetchQueries({
      predicate: (q) => JSON.stringify(q.queryKey).includes('admin-marketplace-usage'),
    });
    expect(await dialog.findByRole('alert')).toHaveTextContent(
      'We could not check what uses this marketplace.',
    );
    expect(dialog.getByRole('button', { name: 'Remove' })).toBeDisabled();
    await user.click(dialog.getByRole('button', { name: 'Remove' }));
    expect(count('POST', '/api/v1/marketplaces/community-misc:remove')).toBe(0);
  });

  it('still shows the server refusal when it blocks a removal the pre-check allowed', async () => {
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    await user.click(rowOf(list, 'Community misc').getByRole('button', { name: 'Remove' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Remove Community misc?' }));
    await waitFor(() => {
      expect(dialog.getByRole('button', { name: 'Remove' })).toBeEnabled();
    });
    queueMockMarketplaceRefusal('remove', 'marketplace_in_use');
    await user.click(dialog.getByRole('button', { name: 'Remove' }));
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('This marketplace cannot be removed yet.');
    expect(screen.queryByRole('dialog', { name: 'Remove Community misc?' })).toBeNull();
  });
});

describe('Admin › Plugins › Marketplaces: the install drawer', () => {
  const region = (drawer: Scope, name: string) => within(drawer.getByRole('region', { name }));

  it('reviews a content plugin list by list and installs it with the plan digest as approval', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.dark-ledger');
    expect(await drawer.findByText('Marketplace signed, tag v2.1.0 verified')).toBeVisible();
    expect(drawer.getByText('Content tier')).toBeVisible();
    expect(drawer.getByText('Apache-2.0', { exact: false })).toBeVisible();
    const pinned = region(drawer, 'Pinned source');
    expect(pinned.getByText(/^a121/)).toBeVisible();
    expect(region(drawer, 'Needs').getByText('No other plugin needed')).toBeVisible();
    const perms = region(drawer, 'Permissions it asks for');
    expect(perms.getByText('density')).toBeVisible();
    expect(perms.getByText('Scopes')).toBeVisible();
    expect(perms.getAllByText('None')).toHaveLength(9);
    const install = drawer.getByRole('button', { name: 'Install 2.1.0' });
    expect(install).toBeDisabled();
    const shown = region(drawer, 'Approving this exact plan').getByText(/^[0-9a-f]{12}$/);
    await user.click(drawer.getByRole('checkbox', { name: 'I reviewed these permissions' }));
    expect(count('POST', '/api/v1/plugins:install')).toBe(0);
    await user.click(install);
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins:install')).toBe(1);
    });
    const body = bodyOf('POST', '/api/v1/plugins:install');
    expect(body).toMatchObject({
      marketplace: 'acme-plugins',
      id: 'acme.dark-ledger',
      version: '2.1.0',
    });
    // The approval is the plan's digest, which the drawer showed (first 12 characters).
    const approve = String(body['approve']);
    expect(approve).toHaveLength(16);
    expect(approve.startsWith(shown.textContent)).toBe(true);
    expect(
      seen.find((r) => r.path === '/api/v1/plugins:install')?.headers.get('Idempotency-Key'),
    ).toBeTruthy();
    expect(await screen.findByText('Dark Ledger skin 2.1.0 is installed')).toBeVisible();
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: /^Install/ })).toBeNull();
    });
    const detail = within(await screen.findByRole('region', { name: 'Acme plugins marketplace' }));
    await waitFor(() => {
      expect(rowOf(detail, 'acme.dark-ledger').getByText('Up to date')).toBeVisible();
    });
  });

  it('shows the diff of an update with the widened rows marked and the removed ones struck', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.sales-digest');
    expect(await drawer.findByText('Marketplace signed, tag v1.1.0 verified')).toBeVisible();
    expect(drawer.getByText('Installed now:', { exact: false })).toHaveTextContent('1.0.0');
    expect(drawer.getByLabelText('Version')).toHaveValue('1.1.0');
    const perms = region(drawer, 'Permission changes since 1.0.0');
    expect(
      perms.getByText(
        'This version asks for more than the installed one. Added rows are marked; removed rows are struck through.',
      ),
    ).toBeVisible();
    expect(perms.getAllByText('Widened')).toHaveLength(3);
    const widened = perms.getByText('notes:write').parentElement as HTMLElement;
    expect(within(widened).getByText('Widened')).toBeVisible();
    const removed = perms.getByText('api.mailer.example').parentElement as HTMLElement;
    expect(within(removed).getByText('Removed')).toBeVisible();
    expect(perms.getByText('api.mailer.example')).toHaveClass('line-through');
    expect(perms.getByText('crm:read').parentElement).not.toHaveTextContent('Widened');
    expect(region(drawer, 'Needs').getByText('Satisfied (0.1.0)')).toBeVisible();
    await user.click(drawer.getByRole('checkbox', { name: 'I reviewed these permissions' }));
    await user.click(drawer.getByRole('button', { name: 'Update to 1.1.0' }));
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins/acme.sales-digest:upgrade')).toBe(1);
    });
    const body = bodyOf('POST', '/api/v1/plugins/acme.sales-digest:upgrade');
    expect(body['version']).toBe('1.1.0');
    expect(typeof body['approve']).toBe('string');
    expect(count('POST', '/api/v1/plugins:install')).toBe(0);
    expect(await screen.findByText('Sales digest pack 1.1.0 is updated')).toBeVisible();
  });

  it('refuses an incompatible or withdrawn version at the plan, with its copy, and keeps Install off', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.sales-digest');
    await drawer.findByText('Marketplace signed, tag v1.1.0 verified');
    const select = drawer.getByLabelText('Version');
    expect(
      within(select).getByRole('option', { name: '1.3.0 (incompatible)' }),
    ).toBeInTheDocument();
    expect(within(select).getByRole('option', { name: '1.0.1 (withdrawn)' })).toBeInTheDocument();
    expect(within(select).getByRole('option', { name: '1.1.0 (latest)' })).toBeInTheDocument();
    await user.selectOptions(select, '1.3.0');
    const alert = await drawer.findByRole('alert');
    expect(alert).toHaveTextContent('This version does not fit this Wrapt.');
    expect(drawer.getByRole('button', { name: 'Update to 1.3.0' })).toBeDisabled();
    await user.selectOptions(select, '1.0.1');
    await waitFor(() => {
      expect(drawer.getByRole('alert')).toHaveTextContent('This version was withdrawn.');
    });
  });

  it('needs an admin build for a native plugin: the plan steps first, the recorded ones after', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.invoice-export');
    expect(await drawer.findByText('Marketplace signed, tag v1.2.0 verified')).toBeVisible();
    expect(drawer.getByText('Native tier')).toBeVisible();
    const needs = region(drawer, 'Needs');
    // The dependency is named, with its id and range in mono beside the name.
    expect(needs.getByText('Ledger')).toBeVisible();
    expect(needs.getByText('· ledger >=0.1.0')).toHaveClass('font-mono');
    expect(needs.getByText('Satisfied (0.1.0)')).toBeVisible();
    const build = region(drawer, 'Needs admin build');
    expect(build.getByText('This is a native plugin: it is compiled into Wrapt.')).toBeVisible();
    // The steps are the plan's own, shown before anything is recorded.
    expect(build.getByText(/Check out the repository at the pinned commit/)).toBeVisible();
    expect(build.queryByText('Clone the repository at the pinned commit.')).toBeNull();
    expect(build.getByText('cargo xtask plugin-lock')).toBeVisible();
    expect(drawer.queryByRole('region', { name: 'Approving this exact plan' })).toBeNull();
    const record = drawer.getByRole('button', { name: 'Record build request' });
    expect(record).toBeDisabled();
    await user.click(drawer.getByRole('checkbox', { name: 'I reviewed these permissions' }));
    await user.click(record);
    expect(await drawer.findByText('Build request recorded.')).toBeVisible();
    expect(build.getByText(/Check out the repository at the pinned commit/)).toBeVisible();
    expect(drawer.getAllByRole('button', { name: 'Close' })).toHaveLength(2);
    expect(drawer.getByRole('button', { name: 'Record build request' })).toBeDisabled();
    expect(
      await screen.findByText('Build request recorded for Invoice export 1.2.0'),
    ).toBeVisible();
  });

  it('lists a dependency that is too old, and shows the refusal when installing anyway', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Community misc', 'community.meeting-notes');
    expect(await drawer.findByText('Unsigned: pinned by commit and hash only')).toBeVisible();
    const needs = region(drawer, 'Needs');
    expect(needs.getByText('Too old or switched off (0.2.0)')).toBeVisible();
    expect(needs.getByText('Satisfied (0.1.0)')).toBeVisible();
    await user.click(drawer.getByRole('checkbox', { name: 'I reviewed these permissions' }));
    await user.click(drawer.getByRole('button', { name: 'Install 0.3.0' }));
    const alert = await drawer.findByRole('alert');
    expect(alert).toHaveTextContent('A required plugin is missing or too old.');
    expect(alert).toHaveTextContent('plugin_dependency_missing');
    expect(screen.queryByText(/is installed/)).toBeNull();
  });

  it('shows service_tier_unsupported from the server', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.sync-bridge');
    await drawer.findByText('Service tier');
    await drawer.findByRole('checkbox', { name: 'I reviewed these permissions' });
    await user.click(drawer.getByRole('checkbox', { name: 'I reviewed these permissions' }));
    await user.click(drawer.getByRole('button', { name: 'Install 0.4.0' }));
    expect(await drawer.findByRole('alert')).toHaveTextContent(
      'Service plugins are not supported yet.',
    );
  });

  it('shows permission_review_required, un-ticks the review and reads the plan again', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.dark-ledger');
    const tick = await drawer.findByRole('checkbox', { name: 'I reviewed these permissions' });
    queueMockMarketplaceRefusal('install', 'permission_review_required', {
      plan_digest: 'f'.repeat(64),
      plugin_id: 'acme.dark-ledger',
    });
    await user.click(tick);
    await user.click(drawer.getByRole('button', { name: 'Install 2.1.0' }));
    expect(await drawer.findByRole('alert')).toHaveTextContent('Review the permissions first.');
    await waitFor(() => {
      expect(tick).not.toBeChecked();
    });
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins:plan')).toBe(2);
    });
  });

  it.each([
    ['hash_mismatch', 'The downloaded content does not match the pinned hash.'],
    ['tag_unsigned', 'The release tag is not signed.'],
    ['tag_signature_invalid', 'The release tag signature does not verify.'],
    ['fetch_failed', 'The repository could not be reached.'],
    ['archive_too_large', 'The download is too large.'],
  ])('shows %s when the plan is refused', async (code, title) => {
    queueMockMarketplaceRefusal('plan', code, undefined, code === 'fetch_failed' ? 503 : 409);
    const user = userEvent.setup();
    const detail = await openMarketplace(user, 'Acme plugins');
    await user.click(rowOf(detail, 'acme.dark-ledger').getByRole('button', { name: 'Install' }));
    const drawer = within(await screen.findByRole('dialog', { name: /^Install/ }));
    expect(await drawer.findByRole('alert')).toHaveTextContent(title);
    expect(drawer.getByRole('button', { name: 'Install 2.1.0' })).toBeDisabled();
  });

  it('shows plugin_id_taken when the server refuses the install', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.dark-ledger');
    const tick = await drawer.findByRole('checkbox', { name: 'I reviewed these permissions' });
    queueMockMarketplaceRefusal('install', 'plugin_id_taken');
    await user.click(tick);
    await user.click(drawer.getByRole('button', { name: 'Install 2.1.0' }));
    expect(await drawer.findByRole('alert')).toHaveTextContent(
      'A plugin with this id is already installed.',
    );
  });
});

describe('Admin › Plugins › Marketplaces: review binding, privileges note, retries, locked source', () => {
  const requestsOf = (path: string) => seen.filter((r) => r.method === 'POST' && r.path === path);
  // A retry of one user action carries the same Idempotency-Key; the first call fails with a 503.
  async function expectOneKeyAcrossRetry(path: string) {
    await waitFor(
      () => {
        expect(requestsOf(path)).toHaveLength(2);
      },
      { timeout: 5000 },
    );
    const [first, second] = requestsOf(path).map((r) => r.headers.get('Idempotency-Key'));
    expect(first).toBeTruthy();
    expect(second).toBe(first);
  }
  const fail503 = (step: Parameters<typeof queueMockMarketplaceRefusal>[0]) => {
    queueMockMarketplaceRefusal(step, 'fetch_failed', undefined, 503);
  };

  it('does not let the review be ticked or sent while the replacement plan loads', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.dark-ledger');
    const tick = await drawer.findByRole('checkbox', { name: 'I reviewed these permissions' });
    queueMockMarketplaceRefusal('install', 'permission_review_required', {
      plan_digest: 'f'.repeat(64),
      plugin_id: 'acme.dark-ledger',
    });
    widenMockPlugin('acme.dark-ledger', 'settings', 'telemetry-opt-in');
    const release = holdMockMarketplace('plan');
    await user.click(tick);
    await user.click(drawer.getByRole('button', { name: 'Install 2.1.0' }));
    expect(await drawer.findByRole('alert')).toHaveTextContent('Review the permissions first.');
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins:plan')).toBe(2);
    });
    // The old plan is still shown, but it cannot be approved any more.
    expect(tick).toBeDisabled();
    expect(tick).not.toBeChecked();
    expect(drawer.getByRole('button', { name: 'Install 2.1.0' })).toBeDisabled();
    await user.click(tick);
    expect(tick).not.toBeChecked();
    expect(count('POST', '/api/v1/plugins:install')).toBe(1);
    release();
    expect(await drawer.findByText('telemetry-opt-in')).toBeVisible();
    await waitFor(() => {
      expect(tick).toBeEnabled();
    });
    expect(tick).not.toBeChecked();
    expect(drawer.getByRole('button', { name: 'Install 2.1.0' })).toBeDisabled();
    await user.click(tick);
    await user.click(drawer.getByRole('button', { name: 'Install 2.1.0' }));
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins:install')).toBe(2);
    });
    const [first, second] = requestsOf('/api/v1/plugins:install').map(
      (r) => (JSON.parse(r.body) as Record<string, unknown>)['approve'],
    );
    expect(typeof second).toBe('string');
    expect(second).not.toBe(first);
    expect(await screen.findByText('Dark Ledger skin 2.1.0 is installed')).toBeVisible();
  });

  it('says a native plugin runs with the server privileges, and says nothing of it for a content plugin', async () => {
    const user = userEvent.setup();
    const native = await openInstall(user, 'Acme plugins', 'acme.invoice-export');
    await native.findByText('Marketplace signed, tag v1.2.0 verified');
    expect(
      native.getByText(
        "A native plugin is compiled into the server and runs with the server's full privileges. Install it only if you trust whoever wrote and reviewed it.",
      ),
    ).toBeVisible();
    await user.click(native.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: /^Install/ })).toBeNull();
    });
    const detail = within(await screen.findByRole('region', { name: 'Acme plugins marketplace' }));
    await user.click(rowOf(detail, 'acme.dark-ledger').getByRole('button', { name: 'Install' }));
    const content = within(await screen.findByRole('dialog', { name: /^Install/ }));
    await content.findByText('Marketplace signed, tag v2.1.0 verified');
    expect(content.queryByText(/runs with the server's full privileges/)).toBeNull();
  });

  it('says before the decision that a program runs with the rights of the server', async () => {
    const warning =
      "This plugin is a program. It runs on this server's computer with the server's rights. What you approve limits what it may do in Wrapt, not on the computer.";
    const says = (_: string, element: Element | null) => element?.textContent === warning;
    const user = userEvent.setup();
    // Any other tier says nothing of it.
    const content = await openInstall(user, 'Acme plugins', 'acme.dark-ledger');
    await content.findByText('Marketplace signed, tag v2.1.0 verified');
    expect(content.queryByText(/This plugin is a program/)).toBeNull();
    await user.click(content.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: /^Install/ })).toBeNull();
    });

    // An update that asks for nothing new says it too: pressing Update is the decision.
    for (const [id, needsApproval] of [
      ['acme.dark-ledger', true],
      ['acme.sales-digest', false],
    ] as const) {
      server.use(
        http.post('/api/v1/plugins:plan', () =>
          HttpResponse.json({
            ...mockInstallPlan('acme-plugins', id),
            tier: 'process',
            requires_approval: needsApproval,
          }),
        ),
      );
      const detail = within(
        await screen.findByRole('region', { name: 'Acme plugins marketplace' }),
      );
      await user.click(rowOf(detail, id).getByRole('button', { name: /^(Install|Update to .*)$/ }));
      const drawer = within(await screen.findByRole('dialog', { name: /^(Install|Update) / }));
      const said = await drawer.findByText(says, { selector: 'span' });
      expect(said).toBeVisible();
      const decision = drawer.getByRole('button', { name: /^(Install|Update to) \d/ });
      expect(
        said.compareDocumentPosition(decision) & Node.DOCUMENT_POSITION_FOLLOWING,
      ).toBeTruthy();
      await user.click(drawer.getByRole('button', { name: 'Cancel' }));
      await waitFor(() => {
        expect(screen.queryByRole('dialog', { name: /^(Install|Update) / })).toBeNull();
      });
    }
  });

  it('does not promise that the recorded build request appears as pending', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.invoice-export');
    await user.click(await drawer.findByRole('checkbox', { name: 'I reviewed these permissions' }));
    await user.click(drawer.getByRole('button', { name: 'Record build request' }));
    expect(await drawer.findByText('Build request recorded.')).toBeVisible();
    expect(drawer.queryByText(/appears here as pending/)).toBeNull();
  });

  it('keeps one idempotency key when an install is retried after a 503', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.dark-ledger');
    await user.click(await drawer.findByRole('checkbox', { name: 'I reviewed these permissions' }));
    fail503('install');
    await user.click(drawer.getByRole('button', { name: 'Install 2.1.0' }));
    await expectOneKeyAcrossRetry('/api/v1/plugins:install');
  });

  it('keeps one idempotency key when a preview is retried after a 503', async () => {
    const user = userEvent.setup();
    await openMarketplaces(user);
    await user.click(screen.getByRole('button', { name: 'Add marketplace' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add marketplace' }));
    await user.type(dialog.getByLabelText('Git URL'), 'https://git.plugins.example/new-market');
    fail503('preview');
    await user.click(dialog.getByRole('button', { name: 'Preview' }));
    await expectOneKeyAcrossRetry('/api/v1/marketplaces:preview');
  });

  it('keeps one idempotency key when an add is retried after a 503', async () => {
    const user = userEvent.setup();
    await openMarketplaces(user);
    await user.click(screen.getByRole('button', { name: 'Add marketplace' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add marketplace' }));
    await user.type(dialog.getByLabelText('Git URL'), 'https://git.plugins.example/new-market');
    await user.click(dialog.getByRole('button', { name: 'Preview' }));
    await dialog.findByRole('region', { name: 'Preview' });
    await user.click(dialog.getByRole('checkbox', { name: 'I verified these fingerprints' }));
    fail503('add');
    await user.click(dialog.getByRole('button', { name: 'Add marketplace' }));
    await expectOneKeyAcrossRetry('/api/v1/marketplaces');
  });

  it('keeps one idempotency key when a refresh is retried after a 503', async () => {
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    await user.click(rowOf(list, 'Acme plugins').getByRole('button', { name: 'Refresh' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Refresh Acme plugins' }));
    fail503('refresh');
    await user.click(dialog.getByRole('button', { name: 'Refresh' }));
    await expectOneKeyAcrossRetry('/api/v1/marketplaces/acme-plugins:refresh');
  });

  it('keeps one idempotency key when a removal is retried after a 503', async () => {
    const user = userEvent.setup();
    const list = await openMarketplaces(user);
    await user.click(rowOf(list, 'Community misc').getByRole('button', { name: 'Remove' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Remove Community misc?' }));
    fail503('remove');
    await user.click(dialog.getByRole('button', { name: 'Remove' }));
    await expectOneKeyAcrossRetry('/api/v1/marketplaces/community-misc:remove');
  });

  it('locks the source while it is previewed and adds exactly what was previewed', async () => {
    const user = userEvent.setup();
    await openMarketplaces(user);
    await user.click(screen.getByRole('button', { name: 'Add marketplace' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add marketplace' }));
    const url = dialog.getByLabelText('Git URL');
    const ref = dialog.getByLabelText('Ref (optional)');
    const subdir = dialog.getByLabelText('Subfolder (optional)');
    await user.type(url, 'https://git.plugins.example/new-market');
    await user.type(ref, 'main');
    const release = holdMockMarketplace('preview');
    await user.click(dialog.getByRole('button', { name: 'Preview' }));
    await waitFor(() => {
      expect(url).toBeDisabled();
    });
    expect(ref).toBeDisabled();
    expect(subdir).toBeDisabled();
    await user.type(url, '-other');
    release();
    await dialog.findByRole('region', { name: 'Preview' });
    await user.click(dialog.getByRole('checkbox', { name: 'I verified these fingerprints' }));
    await user.click(dialog.getByRole('button', { name: 'Add marketplace' }));
    await waitFor(() => {
      expect(count('POST', '/api/v1/marketplaces')).toBe(1);
    });
    expect(bodyOf('POST', '/api/v1/marketplaces')).toMatchObject({
      url: 'https://git.plugins.example/new-market',
      ref_name: 'main',
    });
  });
});

describe('Admin › Plugins › Marketplaces: builds waiting for an admin', () => {
  it('lists nothing while no build was requested', async () => {
    const user = userEvent.setup();
    const detail = await openMarketplace(user, 'Acme plugins');
    await within(await detail.findByRole('table', { name: 'Plugins of Acme plugins' })).findByText(
      'acme.invoice-export',
    );
    expect(screen.queryByRole('region', { name: 'Waiting for an admin build' })).toBeNull();
    expect(await rowOf(detail, 'acme.invoice-export').findByText('Not installed')).toBeVisible();
  });

  it('lists a recorded build request from the server when the marketplace is opened again, with no drawer', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.invoice-export');
    await user.click(await drawer.findByRole('checkbox', { name: 'I reviewed these permissions' }));
    await user.click(drawer.getByRole('button', { name: 'Record build request' }));
    expect(await drawer.findByText('Build request recorded.')).toBeVisible();
    await user.click(drawer.getAllByRole('button', { name: 'Close' })[0] as HTMLElement);
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: /^Install/ })).toBeNull();
    });
    // Leave the marketplace and open it again: the list is the server's, not the drawer's.
    await user.click(
      within(await screen.findByRole('region', { name: 'Acme plugins marketplace' })).getByRole(
        'button',
        { name: /All marketplaces/ },
      ),
    );
    const list = within(await screen.findByRole('table', { name: 'Marketplaces' }));
    await user.click(list.getAllByText('Acme plugins')[0] as HTMLElement);
    const detail = within(await screen.findByRole('region', { name: 'Acme plugins marketplace' }));
    const block = within(await detail.findByRole('region', { name: 'Waiting for an admin build' }));
    expect(block.getByText('Invoice export')).toBeVisible();
    expect(block.getByText('1.2.0')).toBeVisible();
    expect(block.getByText(/requested /)).toBeVisible();
    expect(screen.queryByRole('dialog', { name: /^Install/ })).toBeNull();
    // The steps wait inside a details element, in the server's words.
    expect(block.getByText('Build steps').closest('details')).not.toBeNull();
    expect(block.getByText(/Check out the repository at the pinned commit/)).toBeInTheDocument();
    await waitFor(() => {
      expect(rowOf(detail, 'acme.invoice-export').getByText('Build requested')).toBeVisible();
    });
    expect(rowOf(detail, 'acme.dark-ledger').getByText('Not installed')).toBeVisible();
  });

  it('does not count a waiting build request among the plugins that block a removal', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.invoice-export');
    await user.click(await drawer.findByRole('checkbox', { name: 'I reviewed these permissions' }));
    await user.click(drawer.getByRole('button', { name: 'Record build request' }));
    expect(await drawer.findByText('Build request recorded.')).toBeVisible();
    await user.click(drawer.getAllByRole('button', { name: 'Close' })[0] as HTMLElement);
    await user.click(
      within(await screen.findByRole('region', { name: 'Acme plugins marketplace' })).getByRole(
        'button',
        { name: /All marketplaces/ },
      ),
    );
    const list = within(await screen.findByRole('table', { name: 'Marketplaces' }));
    await user.click(rowOf(list, 'Acme plugins').getByRole('button', { name: 'Remove' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Remove Acme plugins?' }));
    // Acme has an installed plugin too, so it blocks; the pending build is not what blocks it.
    expect(await dialog.findByText('This marketplace cannot be removed yet.')).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Remove' })).toBeDisabled();
    expect(dialog.getByText('Sales digest pack')).toBeVisible();
    expect(dialog.queryByText('Invoice export')).toBeNull();
  });

  it('says the pending builds could not be read, keeps the install column neutral, and retries', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.invoice-export');
    await user.click(await drawer.findByRole('checkbox', { name: 'I reviewed these permissions' }));
    await user.click(drawer.getByRole('button', { name: 'Record build request' }));
    expect(await drawer.findByText('Build request recorded.')).toBeVisible();
    await user.click(drawer.getAllByRole('button', { name: 'Close' })[0] as HTMLElement);
    await user.click(
      within(await screen.findByRole('region', { name: 'Acme plugins marketplace' })).getByRole(
        'button',
        { name: /All marketplaces/ },
      ),
    );
    queueMockMarketplaceRefusal('pending', 'conflict');
    const list = within(await screen.findByRole('table', { name: 'Marketplaces' }));
    await user.click(list.getAllByText('Acme plugins')[0] as HTMLElement);
    const detail = within(await screen.findByRole('region', { name: 'Acme plugins marketplace' }));
    const alert = await detail.findByRole('alert');
    expect(alert).toHaveTextContent("Couldn't load pending builds");
    expect(detail.queryByRole('region', { name: 'Waiting for an admin build' })).toBeNull();
    // Nothing is claimed from data that is not there.
    await detail.findByRole('table', { name: 'Plugins of Acme plugins' });
    expect(detail.queryByText('Not installed')).toBeNull();
    expect(detail.queryByText('Build requested')).toBeNull();
    await user.click(within(alert).getByRole('button', { name: 'Retry' }));
    const block = within(await detail.findByRole('region', { name: 'Waiting for an admin build' }));
    expect(block.getByText('Invoice export')).toBeVisible();
    await waitFor(() => {
      expect(rowOf(detail, 'acme.invoice-export').getByText('Build requested')).toBeVisible();
    });
    expect(detail.queryByRole('alert')).toBeNull();
  });

  it('shows each waiting build as a bordered row, like the mockup .linkrow', async () => {
    const user = userEvent.setup();
    const drawer = await openInstall(user, 'Acme plugins', 'acme.invoice-export');
    await user.click(await drawer.findByRole('checkbox', { name: 'I reviewed these permissions' }));
    await user.click(drawer.getByRole('button', { name: 'Record build request' }));
    expect(await drawer.findByText('Build request recorded.')).toBeVisible();
    await user.click(drawer.getAllByRole('button', { name: 'Close' })[0] as HTMLElement);
    await user.click(
      within(await screen.findByRole('region', { name: 'Acme plugins marketplace' })).getByRole(
        'button',
        { name: /All marketplaces/ },
      ),
    );
    const list = within(await screen.findByRole('table', { name: 'Marketplaces' }));
    await user.click(list.getAllByText('Acme plugins')[0] as HTMLElement);
    const block = within(await screen.findByRole('region', { name: 'Waiting for an admin build' }));
    const row = block.getByText('Invoice export').closest('div') as HTMLElement;
    expect(row).toHaveClass('rounded-[7px]', 'border', 'border-line', 'px-2.5', 'py-[7px]');
  });
});

describe('Admin › Plugins › Marketplaces: mock server rules', () => {
  const body = (version: string, digest: string) => ({
    marketplace: 'acme-plugins',
    id: 'acme.invoice-export',
    version,
    approve: digest,
  });
  async function record(version: string) {
    const plan = await planInstall(
      signed.api,
      { marketplace: 'acme-plugins', id: 'acme.invoice-export', version },
      `plan-${version}`,
    );
    await installPlugin(signed.api, body(version, plan.plan_digest), `install-${version}`);
  }

  it('keeps one waiting build per plugin and version, so 1.1.0 then 1.2.0 leaves two', async () => {
    await record('1.1.0');
    await record('1.2.0');
    await record('1.2.0');
    const list = unwrap(
      await signed.api.request<{ items: { version: string }[] }>(
        'GET',
        '/api/v1/marketplaces/{id}/pending-builds',
        { pathParams: { id: 'acme-plugins' } },
      ),
    );
    expect(list.items.map((x) => x.version).sort()).toEqual(['1.1.0', '1.2.0']);
  });

  it('does not count a purged plugin among the blockers of a removal', async () => {
    setMockMarketplacePluginState('acme.sales-digest', 'purged');
    const usage = unwrap(
      await signed.api.request<{ plugins: unknown[]; removable: boolean }>(
        'GET',
        '/api/v1/marketplaces/{id}/usage',
        { pathParams: { id: 'acme-plugins' } },
      ),
    );
    expect(usage.plugins).toEqual([]);
    expect(usage.removable).toBe(true);
  });
});
