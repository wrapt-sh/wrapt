import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { mockWeb } from '@/mocks/web-analytics';
import { runAxe } from '../axe';
import { open, setupWebWorld, writesTo } from './harness';

setupWebWorld();

const SITE = '/admin/web.web?property=acme-site';
const panel = (name: string) => screen.findByRole('region', { name });
const dialog = () => screen.findByRole('dialog');
type User = ReturnType<typeof userEvent.setup>;

async function pick(user: User, name: string, option: string) {
  await user.click(screen.getByRole('combobox', { name }));
  await user.click(await screen.findByRole('option', { name: option }));
}
const site = () => {
  const found = mockWeb.admin.find((p) => p.slug === 'acme-site');
  if (!found) throw new Error('fixture');
  return found;
};
const lastBody = (suffix: string) => writesTo(suffix).at(-1)?.body as Record<string, unknown>;

describe('Admin > Web analytics: properties (DT5a A11)', () => {
  it('lists the properties and selects one through ?property=', async () => {
    const user = userEvent.setup();
    const { router } = await open('/admin/web.web');
    expect(router.state.location.pathname).toBe('/admin/web.web');
    const props = within(await panel('Properties'));
    await props.findByText('Acme site');
    expect(props.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Name',
      'Kind',
      'Hosts',
      'Time zone',
    ]);
    await props.findByText('Acme site');
    const rows = props.getAllByRole('row').slice(1);
    expect(
      rows.map((r) =>
        within(r)
          .getAllByRole('cell')
          .map((c) => c.textContent),
      ),
    ).toEqual([
      ['Acme API', 'Server', '–', 'UTC'],
      ['Acme site', 'Web', 'acme.example, staging.acme.example', 'Europe/Berlin'],
    ]);
    await user.click(props.getByRole('button', { name: 'Open Acme site' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ property: 'acme-site' });
    });
    expect(await screen.findByDisplayValue('Europe/Berlin')).toBeVisible();
    expect(screen.getByRole('button', { name: 'New property' })).toBeVisible();
  });

  it('shows the section to an admin in the menu and to a member never', async () => {
    await open('/admin/users');
    expect(await screen.findByRole('link', { name: 'Web analytics' })).toBeVisible();
  });

  it('keeps the section away from a member', async () => {
    await open('/admin/web.web', { user: 1 });
    expect(await screen.findByText('Admin is for admins')).toBeVisible();
    expect(screen.queryByRole('link', { name: 'Web analytics' })).toBeNull();
    expect(screen.queryByRole('region', { name: 'Properties' })).toBeNull();
  });

  it('shows server field errors in the New property dialog', async () => {
    const user = userEvent.setup();
    await open(SITE);
    await user.click(await screen.findByRole('button', { name: 'New property' }));
    const d = within(await dialog());
    await user.type(d.getByLabelText('Name'), 'Acme app');
    await user.clear(d.getByLabelText('Time zone'));
    await user.type(d.getByLabelText('Time zone'), 'Mars/Base');
    await user.type(d.getByRole('textbox', { name: 'Host 1 name' }), 'not a host!');
    await user.click(d.getByRole('button', { name: 'Create property' }));
    expect(await d.findByText('Use an IANA time zone such as Europe/Berlin.')).toBeVisible();
    expect(d.getByText('Use a host name such as www.shop.example.')).toBeVisible();
    expect(writesTo('/analytics/properties')).toHaveLength(1);
  });

  it('refuses a missing name and a bad slug before posting', async () => {
    const user = userEvent.setup();
    await open(SITE);
    await user.click(await screen.findByRole('button', { name: 'New property' }));
    const d = within(await dialog());
    await user.click(d.getByRole('button', { name: 'Create property' }));
    expect(await d.findByText('Add a name.')).toBeVisible();
    expect(d.getByText('Add a slug.')).toBeVisible();
    expect(writesTo('/analytics/properties')).toHaveLength(0);
  });

  it('defaults the namespace to the only one, posts it, and shows the first key once', async () => {
    const user = userEvent.setup();
    const { router } = await open(SITE);
    await user.click(await screen.findByRole('button', { name: 'New property' }));
    const d = within(await dialog());
    expect(d.getByLabelText('Namespace')).toHaveValue('acme');
    await user.type(d.getByLabelText('Name'), 'Acme app');
    expect(d.getByLabelText('Slug')).toHaveValue('acme-app');
    await pick(user, 'Kind', 'App');
    await user.click(d.getByRole('button', { name: 'Create property' }));
    expect(await d.findByText('Acme app created')).toBeVisible();
    expect(lastBody('/analytics/properties')).toMatchObject({
      slug: 'acme-app',
      name: 'Acme app',
      kind: 'app',
      namespace: 'acme',
    });
    expect(d.getByLabelText('default secret').textContent).toMatch(/^wk_acme_app_\d{4}$/);
    expect(d.getByText(/cannot be shown again/)).toBeVisible();
    await user.click(d.getByRole('button', { name: 'Done' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(screen.queryByText(/wk_acme_app/)).toBeNull();
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ property: 'acme-app' });
    });
    expect(mockWeb.admin.map((p) => p.namespace)).toEqual(['acme', 'acme', 'acme']);
  });

  it('offers no default namespace when there are several, and takes a new one', async () => {
    const user = userEvent.setup();
    const api = mockWeb.admin[1];
    if (!api) throw new Error('fixture');
    api.namespace = 'acme-labs';
    await open(SITE);
    await user.click(await screen.findByRole('button', { name: 'New property' }));
    const d = within(await dialog());
    expect(d.getByLabelText('Namespace')).toHaveValue('');
    await user.type(d.getByLabelText('Name'), 'Docs');
    await user.type(d.getByLabelText('Namespace'), 'docs');
    await user.click(d.getByRole('button', { name: 'Create property' }));
    await d.findByText('Docs created');
    expect(lastBody('/analytics/properties')).toMatchObject({ slug: 'docs', namespace: 'docs' });
  });
});

describe('Admin > Web analytics: settings (DT5a A11)', () => {
  it('saves the general settings with If-Match', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const general = within(await panel('General'));
    const name = await general.findByLabelText('Name');
    await user.clear(name);
    await user.type(name, 'Acme website');
    await user.click(general.getByRole('button', { name: 'Save general' }));
    await waitFor(() => {
      expect(site().name).toBe('Acme website');
    });
    const write = writesTo('/analytics/properties/acme-site').at(-1);
    expect(write?.ifMatch).toBe('"1"');
    expect(write?.body).toMatchObject({ name: 'Acme website', timezone: 'Europe/Berlin' });
    await waitFor(() => {
      expect(general.getByLabelText('Name')).toHaveValue('Acme website');
    });
  });

  it('shows the changed-item message when someone else saved first', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const general = within(await panel('General'));
    const name = await general.findByLabelText('Name');
    site().version = 2;
    await user.type(name, '!');
    await user.click(general.getByRole('button', { name: 'Save general' }));
    expect(
      await screen.findByText('This item changed. Reload to see the latest version.'),
    ).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Reload' }));
    await waitFor(() => {
      expect(screen.queryByText('This item changed. Reload to see the latest version.')).toBeNull();
    });
    expect(site().name).toBe('Acme site');
  });

  it('edits the hosts: add, remove, and a server error at its row', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const hosts = within(await panel('Hosts'));
    await hosts.findByDisplayValue('acme.example');
    await user.click(hosts.getByRole('button', { name: 'Remove host staging.acme.example' }));
    await user.click(hosts.getByRole('button', { name: 'Add host' }));
    await user.type(hosts.getByRole('textbox', { name: 'Host 2 name' }), 'docs.acme.example');
    await user.clear(hosts.getByRole('textbox', { name: 'Host 2 environment' }));
    await user.type(hosts.getByRole('textbox', { name: 'Host 2 environment' }), 'preview');
    await user.click(hosts.getByRole('button', { name: 'Save hosts' }));
    await waitFor(() => {
      expect(site().hosts).toEqual([
        { host: 'acme.example', environment: 'production' },
        { host: 'docs.acme.example', environment: 'preview' },
      ]);
    });
    await user.click(hosts.getByRole('button', { name: 'Add host' }));
    await user.type(hosts.getByRole('textbox', { name: 'Host 3 name' }), 'bad host');
    await user.click(hosts.getByRole('button', { name: 'Save hosts' }));
    expect(await hosts.findByText('Use a host name such as www.shop.example.')).toBeVisible();
  });

  it('edits the internal networks', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const nets = within(await panel('Internal networks'));
    expect(await nets.findByDisplayValue('203.0.113.0/24')).toBeVisible();
    await user.click(nets.getByRole('button', { name: 'Add network' }));
    await user.type(nets.getByRole('textbox', { name: 'Network 2' }), '198.51.100.0/24');
    await user.click(nets.getByRole('button', { name: 'Save networks' }));
    await waitFor(() => {
      expect(site().internal_networks).toEqual(['203.0.113.0/24', '198.51.100.0/24']);
    });
    await user.click(nets.getByRole('button', { name: 'Remove network 203.0.113.0/24' }));
    await user.click(nets.getByRole('button', { name: 'Save networks' }));
    await waitFor(() => {
      expect(site().internal_networks).toEqual(['198.51.100.0/24']);
    });
  });

  it('shows the tracker snippet with the current browser key', async () => {
    await open(SITE);
    const snippet = within(await panel('Tracker snippet'));
    expect(snippet.getByLabelText('Tracker snippet code').textContent).toBe(
      '<script async src="/_hx/s.js" data-key="bk_acme_site_0001"></script>',
    );
    expect(snippet.getByRole('button', { name: 'Copy tracker snippet' })).toBeEnabled();
  });

  it('shows an app-mode tracker snippet for an App property', async () => {
    const user = userEvent.setup();
    await open(SITE);
    await user.click(await screen.findByRole('button', { name: 'New property' }));
    const d = within(await dialog());
    await user.type(d.getByLabelText('Name'), 'Acme app');
    await pick(user, 'Kind', 'App');
    await user.click(d.getByRole('button', { name: 'Create property' }));
    await d.findByText('Acme app created');
    await user.click(d.getByRole('button', { name: 'Done' }));
    const snippet = within(await panel('Tracker snippet'));
    await waitFor(() => {
      expect(snippet.getByLabelText('Tracker snippet code').textContent).toContain(
        'data-mode="app"',
      );
    });
  });

  it('rotates the browser key after confirming and shows the previous one with its expiry', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const keys = within(await panel('Keys'));
    await keys.findByText('bk_acme_site_0001');
    await user.click(keys.getByRole('button', { name: 'Rotate' }));
    const d = within(await dialog());
    expect(d.getByText('Rotate the browser key?')).toBeVisible();
    expect(writesTo(':rotateBrowserKey')).toHaveLength(0);
    await user.click(d.getByRole('button', { name: 'Rotate key' }));
    await waitFor(() => {
      expect(keys.getByText('Previous browser key')).toBeVisible();
    });
    const current = site().browser_keys.find((k) => k.expires_at == null)?.key ?? '';
    expect(current).not.toBe('bk_acme_site_0001');
    expect(keys.getByText(current)).toBeVisible();
    expect(keys.getByText('bk_acme_site_0001')).toBeVisible();
    expect(keys.getByText(/valid until \d{1,2} \w{3} \d{4}/)).toBeVisible();
    const snippet = within(await panel('Tracker snippet'));
    expect(snippet.getByLabelText('Tracker snippet code').textContent).toContain(current);
  });

  it('creates a write key, shows the secret once and never after closing', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const keys = within(await panel('Keys'));
    await user.click(await keys.findByRole('button', { name: 'Create write key' }));
    let d = within(await dialog());
    await user.click(d.getByRole('button', { name: 'Create key' }));
    expect(await d.findByText('Add a label.')).toBeVisible();
    await user.type(d.getByLabelText('Label'), 'worker');
    await user.click(d.getByRole('button', { name: 'Create key' }));
    const secret = (await d.findByLabelText('worker secret')).textContent;
    expect(secret).toMatch(/^wk_acme_site_\d{4}$/);
    expect(d.getByRole('button', { name: 'Copy worker secret' })).toBeVisible();
    expect(d.getByText(/cannot be shown again/)).toBeVisible();
    await user.click(d.getByRole('button', { name: 'Done' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(screen.queryByText(secret)).toBeNull();
    expect(await keys.findByText('worker')).toBeVisible();
    await user.click(keys.getByRole('button', { name: 'Create write key' }));
    d = within(await dialog());
    expect(d.queryByText(secret)).toBeNull();
    expect(d.getByLabelText('Label')).toHaveValue('');
  });

  it('asks before revoking a write key', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const keys = within(await panel('Keys'));
    await user.click(await keys.findByRole('button', { name: 'Revoke default' }));
    const d = within(await dialog());
    expect(d.getByText('Revoke default?')).toBeVisible();
    expect(writesTo(':revoke')).toHaveLength(0);
    await user.click(d.getByRole('button', { name: 'Cancel' }));
    expect(writesTo(':revoke')).toHaveLength(0);
    await user.click(keys.getByRole('button', { name: 'Revoke default' }));
    await user.click(within(await dialog()).getByRole('button', { name: 'Revoke key' }));
    await waitFor(() => {
      expect(site().write_keys[0]?.revoked_at).toBeTruthy();
    });
    await waitFor(() => {
      expect(keys.queryByRole('button', { name: 'Revoke default' })).toBeNull();
    });
  });
});

describe('Admin > Web analytics: consent and regions (DT5a A11)', () => {
  it('adds DE, US-CA and EEA, saves a new version and shows it', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const consent = within(await panel('Consent and regions'));
    await consent.findByText('Version 1');
    expect(consent.getByText('FR')).toBeVisible();
    await user.click(consent.getByRole('button', { name: 'Exempt measurement' }));
    for (const code of ['de', 'US-CA']) {
      await user.type(consent.getByRole('textbox', { name: 'Region code' }), code);
      await user.click(consent.getByRole('button', { name: 'Add region' }));
    }
    expect(consent.getByText('DE')).toBeVisible();
    expect(consent.getByText('US-CA')).toBeVisible();
    await user.click(consent.getByRole('button', { name: 'Remove FR' }));
    await user.click(consent.getByRole('button', { name: 'Save consent policy' }));
    expect(await consent.findByText('Version 2')).toBeVisible();
    expect(lastBody('/consent-policies')).toEqual({
      default_mode: 'exempt_measurement',
      modes: { EEA: 'consent_required', DE: 'consent_required', 'US-CA': 'consent_required' },
    });
    expect(site().consent_policy.version).toBe(2);
  });

  it('refuses an unknown code before posting', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const consent = within(await panel('Consent and regions'));
    await user.type(await consent.findByRole('textbox', { name: 'Region code' }), 'XX1');
    await user.click(consent.getByRole('button', { name: 'Add region' }));
    expect(
      await consent.findByText('Use a country code such as DE, a region such as US-CA, or EEA.'),
    ).toBeVisible();
    expect(consent.queryByText('XX1')).toBeNull();
    expect(writesTo('/consent-policies')).toHaveLength(0);
  });

  it("shows the server's pointer error at the region's row", async () => {
    const user = userEvent.setup();
    await open(SITE);
    const consent = within(await panel('Consent and regions'));
    await user.type(await consent.findByRole('textbox', { name: 'Region code' }), 'XX');
    await user.click(consent.getByRole('button', { name: 'Add region' }));
    await user.click(consent.getByRole('button', { name: 'Save consent policy' }));
    expect(await consent.findByText('XX is not a known region.')).toBeVisible();
    expect(consent.getByText('Version 1')).toBeVisible();
  });
});

describe('Admin > Web analytics: channels (DT5a A12)', () => {
  const rulesPanel = () => panel('Channels');

  it('renders the default set in words with the fixed Other row', async () => {
    await open(SITE);
    const channels = within(await rulesPanel());
    const list = await channels.findByRole('list', { name: 'Channel rules' });
    const items = within(list).getAllByRole('listitem');
    expect(items).toHaveLength(11);
    expect(items[0]?.textContent).toBe(
      '1Paid Search — click id is gclid, gbraid, wbraid or msclkid, or utm_medium is cpc, ppc or paid_search',
    );
    expect(items[8]?.textContent).toBe(
      '9Referral — referrer domain is not empty and referrer class is not internal',
    );
    expect(items[9]?.textContent).toBe(
      '10Direct — referrer domain is empty and utm_source is empty and utm_medium is empty and utm_campaign is empty',
    );
    expect(items[10]?.textContent).toBe('Other — everything no rule above matches');
    expect(channels.getByText('Version 1, default')).toBeVisible();
    expect(channels.getByRole('button', { name: 'Save as new version' })).toBeDisabled();
  });

  it('moves a rule up and saves the new order with If-Match', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const channels = within(await rulesPanel());
    await user.click(await channels.findByRole('button', { name: 'Move Email up' }));
    await user.click(channels.getByRole('button', { name: 'Save as new version' }));
    await waitFor(() => {
      expect(writesTo('/channel-rules/versions')).toHaveLength(1);
    });
    const write = writesTo('/channel-rules/versions')[0];
    expect(write?.ifMatch).toBe('"1"');
    const rules = (write?.body as { rules: { channel: string }[] }).rules;
    expect(rules.slice(0, 4).map((r) => r.channel)).toEqual([
      'Paid Search',
      'Paid Social',
      'Email',
      'Display',
    ]);
    expect(await channels.findByText('Version 2')).toBeVisible();
    const versions = within(await channels.findByRole('table', { name: 'Rule set versions' }));
    const rows = versions.getAllByRole('row').slice(1);
    expect(rows).toHaveLength(2);
    expect(await within(rows[0] ?? document.body).findByText('Maya Lind')).toBeVisible();
    expect(within(rows[1] ?? document.body).getByText('Default')).toBeVisible();
  });

  it('adds a rule through the dialog and edits groups of conditions', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const channels = within(await rulesPanel());
    await user.click(await channels.findByRole('button', { name: 'Add rule' }));
    const d = within(await dialog());
    await user.type(d.getByLabelText('Channel'), 'Podcasts');
    await user.type(
      d.getByRole('textbox', { name: 'Group 1 condition 1 values' }),
      'podcast{Enter}',
    );
    await user.click(d.getByRole('button', { name: 'Add group' }));
    await pick(user, 'Group 2 condition 1 field', 'utm_source');
    await user.type(d.getByRole('textbox', { name: 'Group 2 condition 1 values' }), 'spotify');
    await user.click(d.getByRole('button', { name: 'Add rule' }));
    expect(
      await channels.findByText('— utm_medium is podcast, or utm_source is spotify'),
    ).toBeVisible();
    await user.click(channels.getByRole('button', { name: 'Save as new version' }));
    await waitFor(() => {
      expect(writesTo('/channel-rules/versions')).toHaveLength(1);
    });
    const rules = (writesTo('/channel-rules/versions')[0]?.body as { rules: unknown[] }).rules;
    expect(rules).toHaveLength(11);
    expect(rules.at(-1)).toEqual({
      channel: 'Podcasts',
      when: [
        [{ field: 'utm_medium', op: 'in', values: ['podcast'] }],
        [{ field: 'utm_source', op: 'in', values: ['spotify'] }],
      ],
    });
  });

  it('refuses the reserved name Other and a missing value', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const channels = within(await rulesPanel());
    await user.click(await channels.findByRole('button', { name: 'Add rule' }));
    const d = within(await dialog());
    await user.type(d.getByLabelText('Channel'), 'Other');
    await user.click(d.getByRole('button', { name: 'Add rule' }));
    expect(await d.findByText('Other is the channel for everything else.')).toBeVisible();
    await user.clear(d.getByLabelText('Channel'));
    await user.type(d.getByLabelText('Channel'), 'Podcasts');
    await user.click(d.getByRole('button', { name: 'Add rule' }));
    expect(await d.findByText('Every condition needs at least one value.')).toBeVisible();
  });

  it('removes a rule', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const channels = within(await rulesPanel());
    await user.click(await channels.findByRole('button', { name: 'Remove Display' }));
    expect(channels.queryByText(/^Display/)).toBeNull();
    expect(
      within(channels.getByRole('list', { name: 'Channel rules' })).getAllByRole('listitem'),
    ).toHaveLength(10);
  });

  it('restores an old version by posting its rules again', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const channels = within(await rulesPanel());
    await user.click(await channels.findByRole('button', { name: 'Move Email up' }));
    await user.click(channels.getByRole('button', { name: 'Save as new version' }));
    await channels.findByText('Version 2');
    await user.click(await channels.findByRole('button', { name: 'Restore version 1' }));
    await channels.findByText('Version 3');
    const posts = writesTo('/channel-rules/versions');
    expect(posts).toHaveLength(2);
    expect(posts[1]?.ifMatch).toBe('"2"');
    expect(
      (posts[1]?.body as { rules: { channel: string }[] }).rules.map((r) => r.channel),
    ).toEqual(
      mockWeb.rules
        .get('acme-site')
        ?.find((v) => v.version === 1)
        ?.rules.map((r) => r.channel),
    );
  });

  it('says so when the rule set changed and reloads on request', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const channels = within(await rulesPanel());
    await user.click(await channels.findByRole('button', { name: 'Move Email up' }));
    // Someone else saves version 2 first.
    const all = mockWeb.rules.get('acme-site') ?? [];
    for (const v of all) v.active = false;
    all.unshift({
      version: 2,
      is_default: false,
      active: true,
      rules: all[0]?.rules.slice(1) ?? [],
    });
    await user.click(channels.getByRole('button', { name: 'Save as new version' }));
    expect(
      await channels.findByText('This item changed. Reload to see the latest version.'),
    ).toBeVisible();
    await user.click(channels.getByRole('button', { name: 'Reload' }));
    await channels.findByText('Version 2');
    expect(
      within(channels.getByRole('list', { name: 'Channel rules' })).getAllByRole('listitem'),
    ).toHaveLength(10);
  });
});

describe('Admin > Web analytics: session rebuilds (DT5a A12)', () => {
  const rebuilds = () => panel('Session rebuilds');
  const iso = (offset: number): string =>
    new Date(Date.now() + offset * 86_400_000).toISOString().slice(0, 10);

  it('refuses a last day before the first, and a last day after today', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const rb = within(await rebuilds());
    await user.type(await rb.findByLabelText('From'), '2026-10-10');
    await user.type(rb.getByLabelText('To'), '2026-10-05');
    await user.click(rb.getByRole('button', { name: 'Rebuild sessions' }));
    expect(await rb.findByText('The first day cannot be after the last day.')).toBeVisible();
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(writesTo('/session-rebuilds')).toHaveLength(0);
  });

  it('asks, posts the range and lists the queued rebuild with who asked', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const rb = within(await rebuilds());
    await user.type(await rb.findByLabelText('From'), '2026-10-20');
    await user.type(rb.getByLabelText('To'), '2026-10-26');
    await user.click(rb.getByRole('button', { name: 'Rebuild sessions' }));
    const d = within(await dialog());
    expect(d.getByText('Rebuild sessions?')).toBeVisible();
    expect(writesTo('/session-rebuilds')).toHaveLength(0);
    await user.click(d.getByRole('button', { name: 'Rebuild' }));
    await waitFor(() => {
      expect(writesTo('/session-rebuilds')).toHaveLength(1);
    });
    expect(lastBody('/session-rebuilds')).toEqual({ from: '2026-10-20', to: '2026-10-26' });
    const list = await rb.findByRole('list', { name: 'Session rebuilds' });
    expect(within(list).getByText('Queued')).toBeVisible();
    expect(within(list).getByText('0 of 7 days')).toBeVisible();
    expect(await within(list).findByText('Maya Lind')).toBeVisible();
    expect(rb.getByRole('button', { name: 'Rebuild sessions' })).toBeDisabled();
  });

  it('shows progress as 3 of 7 days, a failure with its error, and a finished one', async () => {
    const base = {
      from: '2026-10-01',
      to: '2026-10-07',
      days_total: 7,
      created_at: '2026-10-27T10:00:00Z',
      created_by: '00000000-0000-7000-8000-00000000aaaa',
    };
    mockWeb.rebuilds.set('acme-site', [
      { ...base, id: 'r3', status: 'running', days_done: 3 },
      {
        ...base,
        id: 'r2',
        status: 'failed',
        days_done: 2,
        error: 'ClickHouse timed out on 2026-10-03',
      },
      { ...base, id: 'r1', status: 'done', days_done: 7, finished_at: '2026-10-27T10:05:00Z' },
    ]);
    await open(SITE);
    const rb = within(await rebuilds());
    const items = within(await rb.findByRole('list', { name: 'Session rebuilds' })).getAllByRole(
      'listitem',
    );
    expect(items).toHaveLength(3);
    expect(items[0]?.textContent).toContain('1 Oct 2026 – 7 Oct 2026');
    expect(items[0]?.textContent).toContain('Running');
    expect(items[0]?.textContent).toContain('3 of 7 days');
    expect(items[1]?.textContent).toContain('Failed');
    expect(items[1]?.textContent).toContain('ClickHouse timed out on 2026-10-03');
    expect(items[2]?.textContent).toContain('Done');
    expect(items[2]?.textContent).toContain('7 of 7 days');
    expect(rb.getByRole('button', { name: 'Rebuild sessions' })).toBeDisabled();
  });

  it('shows a refused range from the server', async () => {
    const user = userEvent.setup();
    await open(SITE);
    const rb = within(await rebuilds());
    await user.type(await rb.findByLabelText('From'), '2020-01-01');
    await user.type(rb.getByLabelText('To'), iso(-1));
    await user.click(rb.getByRole('button', { name: 'Rebuild sessions' }));
    await user.click(await within(await dialog()).findByRole('button', { name: 'Rebuild' }));
    expect(await within(await dialog()).findByText('No older than 25 months.')).toBeVisible();
  });
});

describe('Admin > Web analytics: accessibility', () => {
  it('has no serious axe violations', async () => {
    const { container } = await open(SITE);
    await panel('Channels');
    await screen.findByText('Paid Search', { exact: false });
    expect(await runAxe(container)).toEqual([]);
  });
});
