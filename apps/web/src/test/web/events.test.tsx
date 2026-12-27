import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { eventsTabFor, mockWeb } from '@/mocks/web-analytics';
import { runAxe } from '../axe';
import { open, server, setupWebWorld, writesTo } from './harness';

setupWebWorld();

const eventsPanel = () => screen.findByRole('region', { name: 'Events' });
const goalsPanel = () => screen.findByRole('region', { name: 'Goals' });
const dialog = () => screen.findByRole('dialog');

/** Picks an option of a Select by its accessible name. */
async function pick(user: ReturnType<typeof userEvent.setup>, name: string, option: string) {
  await user.click(screen.getByRole('combobox', { name }));
  await user.click(await screen.findByRole('option', { name: option }));
}

describe('Events tab (DT5a A10)', () => {
  it('lists the virtual events with their rule in words, and the goals with what they match', async () => {
    await open('/web?tab=events');
    const events = within(await eventsPanel());
    expect(events.getByText('Defined in code or here. No tag manager.')).toBeVisible();
    expect(events.getAllByRole('columnheader').map((h) => h.textContent)).toEqual([
      'Event',
      'Kind',
      'Fires on',
      'Last 7 days',
    ]);
    await events.findByText('pricing_billing_toggle');
    const rows = events.getAllByRole('row').slice(1);
    expect(
      rows
        .map((r) =>
          within(r)
            .getAllByRole('cell')
            .map((c) => c.textContent),
        )
        .filter((cells) => cells[1] === 'virtual'),
    ).toEqual([
      [
        'pricing_billing_toggle',
        'virtual',
        'Click on [data-track=billing-toggle] on /pricing',
        '212',
      ],
      ['webinar_signup', 'virtual', 'Form submit with [form_id=webinar]', '–'],
    ]);
    const goals = within(await goalsPanel());
    await goals.findByText('Read the docs');
    const items = goals.getAllByRole('listitem').map((li) => li.textContent);
    expect(items).toEqual([
      'Looked at billing options150 sessionsVirtual event Pricing billing toggle',
      'Read the docs412 sessionsVisit /docs/*',
      'Signed up on Team64 sessionsEvent signup_completed where properties.plan = team',
    ]);
  });

  it('shows New event and New goal to a member', async () => {
    await open('/web?tab=events', { user: 1 });
    await eventsPanel();
    expect(screen.getByRole('button', { name: 'New event' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'New goal' })).toBeEnabled();
  });

  it('shows no New buttons to a user who cannot write, and read-only dialogs', async () => {
    for (const path of [
      '/web/properties',
      '/web/properties/acme-site/goals',
      '/web/properties/acme-site/virtual-events',
    ])
      server.use(
        http.get(`/api/v1${path}`, ({ request }) => {
          const archived = new URL(request.url).searchParams.get('archived') === 'true';
          if (path.endsWith('properties')) return HttpResponse.json({ items: mockWeb.properties });
          const all = path.endsWith('goals') ? mockWeb.goals : mockWeb.events;
          return HttpResponse.json({
            items: all.filter((i) => (i.archived_at != null) === archived),
          });
        }),
      );
    server.use(
      http.get('/api/v1/web/properties/:property/events', () =>
        HttpResponse.json(eventsTabFor('acme-site')),
      ),
    );
    const user = userEvent.setup();
    await open('/web?tab=events', { user: 2 });
    const events = await eventsPanel();
    expect(screen.queryByRole('button', { name: 'New event' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'New goal' })).toBeNull();
    await user.click(await within(events).findByRole('button', { name: 'webinar_signup' }));
    const d = within(await dialog());
    expect(d.getByRole('textbox', { name: 'Name' })).toBeDisabled();
    expect(d.queryByRole('button', { name: 'Save' })).toBeNull();
    expect(d.queryByRole('button', { name: 'Archive event' })).toBeNull();
    expect(d.queryByRole('button', { name: 'Add rule' })).toBeNull();
    expect(d.getAllByRole('button', { name: 'Close' }).length).toBeGreaterThan(0);
  });

  it('creates a virtual event: the slug follows the name until edited', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await eventsPanel();
    await user.click(screen.getByRole('button', { name: 'New event' }));
    const d = within(await dialog());
    const slug = d.getByRole('textbox', { name: 'Slug' });
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'Docs search');
    expect(slug).toHaveValue('docs_search');
    await user.clear(slug);
    await user.type(slug, 'search_used');
    await user.type(d.getByRole('textbox', { name: 'Name' }), ' box');
    expect(slug).toHaveValue('search_used');
    await user.type(d.getByRole('textbox', { name: 'Description' }), 'Typing in the search box');
    await pick(user, 'Event type', 'Form submit');
    await pick(user, 'Rule 1 field', 'Form id');
    await user.type(d.getByRole('textbox', { name: 'Rule 1 value' }), 'search');
    await user.click(d.getByRole('button', { name: 'Add rule' }));
    await pick(user, 'Rule 2 field', 'Page path');
    await pick(user, 'Rule 2 operator', 'starts with');
    await user.type(d.getByRole('textbox', { name: 'Rule 2 value' }), '/docs');
    await user.click(d.getByRole('button', { name: 'Create event' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    const sent = writesTo('/virtual-events')[0];
    expect(sent?.method).toBe('POST');
    expect(sent?.body).toEqual({
      slug: 'search_used',
      name: 'Docs search box',
      description: 'Typing in the search box',
      event: '$form_submit',
      rules: [
        { field: 'form_id', op: 'eq', value: 'search' },
        { field: 'path', op: 'starts_with', value: '/docs' },
      ],
    });
    const events = within(await eventsPanel());
    expect(
      await events.findByText('Form submit with [form_id=search] on a path starting with /docs'),
    ).toBeVisible();
    expect(screen.getByRole('button', { name: /^Events8/ })).toBeVisible();
  });

  it('removes a rule but keeps at least one, and stops adding at ten', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await eventsPanel();
    await user.click(screen.getByRole('button', { name: 'New event' }));
    const d = within(await dialog());
    expect(d.getByRole('button', { name: 'Remove rule 1' })).toBeDisabled();
    await user.click(d.getByRole('button', { name: 'Add rule' }));
    await user.click(d.getByRole('button', { name: 'Remove rule 1' }));
    expect(d.queryByRole('group', { name: 'Rule 2' })).toBeNull();
    for (let i = 0; i < 9; i++) await user.click(d.getByRole('button', { name: 'Add rule' }));
    expect(d.getAllByRole('group', { name: /^Rule \d+$/ })).toHaveLength(10);
    expect(d.getByRole('button', { name: 'Add rule' })).toBeDisabled();
  });

  it('edits an event with If-Match and a fixed slug', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await user.click(
      await within(await eventsPanel()).findByRole('button', { name: 'webinar_signup' }),
    );
    const d = within(await dialog());
    expect(d.getByRole('textbox', { name: 'Slug' })).toHaveAttribute('readonly');
    const name = d.getByRole('textbox', { name: 'Name' });
    await user.clear(name);
    await user.type(name, 'Webinar form');
    await user.click(d.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    const sent = writesTo('/virtual-events/webinar_signup')[0];
    expect(sent?.method).toBe('PATCH');
    expect(sent?.ifMatch).toBe('"1"');
    expect(sent?.body).toMatchObject({ name: 'Webinar form' });
    expect(mockWeb.events.find((e) => e.slug === 'webinar_signup')?.version).toBe(2);
  });

  it('opens an event from its row, not only its name', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    const events = within(await eventsPanel());
    await user.click(await events.findByText('Form submit with [form_id=webinar]'));
    expect(await screen.findByRole('heading', { name: 'Edit event' })).toBeVisible();
  });

  it('answers a stale version with the reload message, then reloads the latest', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await user.click(
      await within(await eventsPanel()).findByRole('button', { name: 'webinar_signup' }),
    );
    const d = within(await dialog());
    const stored = mockWeb.events.find((e) => e.slug === 'webinar_signup');
    if (!stored) throw new Error('fixture');
    stored.name = 'Webinar (changed elsewhere)';
    stored.version = 2;
    await user.type(d.getByRole('textbox', { name: 'Name' }), ' mine');
    await user.click(d.getByRole('button', { name: 'Save' }));
    expect(
      await d.findByText('This item changed. Reload to see the latest version.'),
    ).toBeVisible();
    // The typed text is still there until the person reloads.
    expect(d.getByRole('textbox', { name: 'Name' })).toHaveValue('Webinar signup mine');
    await user.click(d.getByRole('button', { name: 'Reload' }));
    await waitFor(() => {
      expect(within(screen.getByRole('dialog')).getByRole('textbox', { name: 'Name' })).toHaveValue(
        'Webinar (changed elsewhere)',
      );
    });
    expect(screen.queryByText(/This item changed/)).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writesTo('/virtual-events/webinar_signup').at(-1)?.ifMatch).toBe('"2"');
  });

  it('shows server 422 errors at their fields', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await eventsPanel();
    await user.click(screen.getByRole('button', { name: 'New event' }));
    const d = within(await dialog());
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'Empty rule');
    await user.click(d.getByRole('button', { name: 'Create event' }));
    const group = d.getByRole('group', { name: 'Rule 1' });
    expect(await d.findByText('Use 1 to 200 characters.')).toBeVisible();
    expect(group.parentElement).toContainElement(screen.getByText('Use 1 to 200 characters.'));
    expect(d.getByRole('textbox', { name: 'Rule 1 value' })).toHaveAttribute(
      'aria-invalid',
      'true',
    );
  });

  it('shows a duplicate slug at the slug field', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await eventsPanel();
    await user.click(screen.getByRole('button', { name: 'New event' }));
    const d = within(await dialog());
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'Webinar signup');
    await user.type(d.getByRole('textbox', { name: 'Rule 1 value' }), 'x');
    await user.click(d.getByRole('button', { name: 'Create event' }));
    expect(await d.findByText('This slug is already used in this property.')).toBeVisible();
  });

  it('asks before archiving, then removes the event', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await user.click(
      await within(await eventsPanel()).findByRole('button', { name: 'webinar_signup' }),
    );
    const d = within(await dialog());
    await user.click(d.getByRole('button', { name: 'Archive event' }));
    expect(d.getByText('Archive Webinar signup? It leaves the list.')).toBeVisible();
    expect(writesTo(':archive')).toHaveLength(0);
    await user.click(d.getByRole('button', { name: 'Cancel' }));
    expect(d.getByRole('button', { name: 'Archive event' })).toBeVisible();
    await user.click(d.getByRole('button', { name: 'Archive event' }));
    await user.click(d.getByRole('button', { name: 'Archive' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writesTo('/virtual-events/webinar_signup:archive')[0]?.ifMatch).toBe('"1"');
    await waitFor(() => {
      expect(
        within(screen.getByRole('region', { name: 'Events' })).queryByText('webinar_signup'),
      ).toBeNull();
    });
  });

  it('names the goals that use an event when archiving is refused (409 in_use)', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await user.click(
      await within(await eventsPanel()).findByRole('button', { name: 'pricing_billing_toggle' }),
    );
    const d = within(await dialog());
    await user.click(d.getByRole('button', { name: 'Archive event' }));
    await user.click(d.getByRole('button', { name: 'Archive' }));
    expect(
      await d.findByText('Used by Looked at billing options. Change or archive those goals first.'),
    ).toBeVisible();
    expect(mockWeb.events.find((e) => e.slug === 'pricing_billing_toggle')?.archived_at).toBeNull();
  });
});

describe('Goals (DT5a A10)', () => {
  it('creates a page path goal and shows it in words', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await goalsPanel();
    await user.click(screen.getByRole('button', { name: 'New goal' }));
    const d = within(await dialog());
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'Read pricing');
    expect(d.getByRole('textbox', { name: 'Slug' })).toHaveValue('read_pricing');
    await user.click(d.getByRole('button', { name: 'Page path' }));
    await user.type(d.getByRole('textbox', { name: 'Path pattern' }), '/pricing');
    await user.click(d.getByRole('button', { name: 'Create goal' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writesTo('/goals')[0]?.body).toEqual({
      slug: 'read_pricing',
      name: 'Read pricing',
      description: '',
      kind: 'path',
      definition: { pattern: '/pricing' },
    });
    expect(await within(await goalsPanel()).findByText('Visit /pricing')).toBeVisible();
  });

  it('creates an event goal with a property filter', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await goalsPanel();
    await user.click(screen.getByRole('button', { name: 'New goal' }));
    const d = within(await dialog());
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'Paid signup');
    await user.type(d.getByRole('textbox', { name: 'Event name' }), 'signup_completed');
    await user.click(d.getByRole('button', { name: 'Add filter' }));
    await pick(user, 'Filter 1 field', 'Property');
    await user.type(d.getByRole('textbox', { name: 'Filter 1 property key' }), 'plan');
    await user.type(d.getByRole('textbox', { name: 'Filter 1 value' }), 'pro');
    await user.click(d.getByRole('button', { name: 'Create goal' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writesTo('/goals')[0]?.body).toMatchObject({
      kind: 'event',
      definition: {
        event: 'signup_completed',
        filters: [{ field: 'properties.plan', op: 'eq', value: 'pro' }],
      },
    });
    expect(
      await within(await goalsPanel()).findByText(
        'Event signup_completed where properties.plan = pro',
      ),
    ).toBeVisible();
  });

  it('creates a virtual-event goal from the picker, which shows names', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await goalsPanel();
    await user.click(screen.getByRole('button', { name: 'New goal' }));
    const d = within(await dialog());
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'Webinar goal');
    await user.click(d.getByRole('button', { name: 'Virtual event' }));
    await user.click(d.getByRole('combobox', { name: 'Virtual event' }));
    const options = (await screen.findAllByRole('option')).map((o) => o.textContent);
    expect(options).toEqual(['Pricing billing toggle', 'Webinar signup']);
    await user.click(screen.getByRole('option', { name: 'Webinar signup' }));
    await user.click(d.getByRole('button', { name: 'Create goal' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writesTo('/goals')[0]?.body).toMatchObject({
      kind: 'virtual_event',
      definition: { virtual_event: 'webinar_signup' },
    });
  });

  it('shows a bad path pattern at its field', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await goalsPanel();
    await user.click(screen.getByRole('button', { name: 'New goal' }));
    const d = within(await dialog());
    await user.type(d.getByRole('textbox', { name: 'Name' }), 'Bad');
    await user.click(d.getByRole('button', { name: 'Page path' }));
    await user.type(d.getByRole('textbox', { name: 'Path pattern' }), '/a*b');
    await user.click(d.getByRole('button', { name: 'Create goal' }));
    const field = d.getByRole('textbox', { name: 'Path pattern' });
    expect(await d.findByText('Use an exact path or a prefix ending in *.')).toBeVisible();
    expect(field).toHaveAttribute('aria-invalid', 'true');
  });

  it('edits a goal with If-Match and archives it after confirmation', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await user.click(
      await within(await goalsPanel()).findByRole('button', { name: /Read the docs/ }),
    );
    const d = within(await dialog());
    expect(d.getByRole('textbox', { name: 'Path pattern' })).toHaveValue('/docs/*');
    const name = d.getByRole('textbox', { name: 'Name' });
    await user.clear(name);
    await user.type(name, 'Docs reader');
    await user.click(d.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writesTo('/goals/read_docs')[0]).toMatchObject({ method: 'PATCH', ifMatch: '"1"' });
    await user.click(
      await within(await goalsPanel()).findByRole('button', { name: /Docs reader/ }),
    );
    const again = within(await dialog());
    await again.findByRole('button', { name: 'Archive goal' });
    await user.click(again.getByRole('button', { name: 'Archive goal' }));
    await user.click(again.getByRole('button', { name: 'Archive' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(writesTo('/goals/read_docs:archive')[0]?.ifMatch).toBe('"2"');
    await waitFor(() => {
      expect(
        within(screen.getByRole('region', { name: 'Goals' })).queryByText(/Docs reader/),
      ).toBeNull();
    });
  });

  it('answers a stale goal with the reload message', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await user.click(
      await within(await goalsPanel()).findByRole('button', { name: /Read the docs/ }),
    );
    const d = within(await dialog());
    const stored = mockWeb.goals.find((g) => g.slug === 'read_docs');
    if (stored) stored.version = 5;
    await user.type(d.getByRole('textbox', { name: 'Name' }), '!');
    await user.click(d.getByRole('button', { name: 'Save' }));
    expect(
      await d.findByText('This item changed. Reload to see the latest version.'),
    ).toBeVisible();
    expect(d.getByRole('button', { name: 'Reload' })).toBeVisible();
  });
});

describe('keyboard and accessibility', () => {
  it('has no axe violations in the dialogs', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await user.click(
      await within(await eventsPanel()).findByRole('button', { name: 'pricing_billing_toggle' }),
    );
    await dialog();
    expect(await runAxe(document.body)).toEqual([]);
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    await user.click(screen.getByRole('button', { name: 'New goal' }));
    await dialog();
    expect(await runAxe(document.body)).toEqual([]);
  });

  it('moves focus through the dialog fields in reading order and closes on Escape', async () => {
    const user = userEvent.setup();
    await open('/web?tab=events');
    await eventsPanel();
    await user.click(screen.getByRole('button', { name: 'New event' }));
    const d = await dialog();
    const seen: string[] = [];
    for (let i = 0; i < 14; i++) {
      await user.tab();
      const el = document.activeElement;
      if (!d.contains(el)) break;
      seen.push(el?.getAttribute('aria-label') ?? el?.id.replace(/^.*-/, '') ?? '');
    }
    const at = (needle: string) => seen.findIndex((s) => s.includes(needle));
    expect(at('name')).toBeLessThan(at('slug'));
    expect(at('slug')).toBeLessThan(at('description'));
    expect(at('description')).toBeLessThan(at('Event type'));
    expect(at('Event type')).toBeLessThan(at('Rule 1 field'));
    expect(at('Rule 1 field')).toBeLessThan(at('Rule 1 operator'));
    expect(at('Rule 1 operator')).toBeLessThan(at('Rule 1 value'));
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });
});
