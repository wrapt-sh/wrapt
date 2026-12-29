import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { entityKey } from '@wrapt/api-client/query';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { runAxe } from '@/test/axe';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { mockBootstrap } from '../mocks/user';
import { initProjects, resetProjects, setCommittedSlug } from '../projects/store';
import type { ResolvedRef } from '../refs/types';
import type { Role } from '../sdk/manifest';
import type { DirectoryPeek } from './directory-api';

// Names of people are plain text here; everything else is real, over MSW.
vi.mock('../people/sdk', async (original) => ({
  ...(await original<typeof import('../people/sdk')>()),
  PersonName: ({ userId }: { userId: string }) => <span>{`Person ${userId}`}</span>,
}));

const source = (
  plugin: string,
  name: string,
  method: string,
  since: string,
  state = 'enabled',
) => ({
  plugin,
  name,
  state,
  method,
  since,
});
const WEB = source('web-analytics', 'Web Analytics', 'form', '2026-11-03T09:00:00Z');
const MEETINGS = source('meetings', 'Meetings', 'meeting', '2026-11-12T09:00:00Z');
const CRM_OFF = source('crm', 'CRM', 'manual', '2026-10-02T09:00:00Z', 'disabled');
const REVENUE = source('revenue', 'Revenue Analytics', 'stripe_metadata', '2026-10-02T09:00:00Z');

const DAY = 86_400_000;
const later = new Date(Date.now() + 60 * DAY).toISOString();

const merge = (over: Partial<DirectoryPeek['merges'][number]> = {}) => ({
  merge_id: '0198a000-0000-7000-8000-000000000219',
  from: { ref: 'P-219', name: 'Maya O.' },
  at: '2026-11-28T10:00:00Z',
  by: 'u-nadia',
  undo_until: later,
  nothing_to_restore: [],
  ...over,
});

const person = (over: Partial<DirectoryPeek> = {}): DirectoryPeek => ({
  id: '0198a000-0000-7000-8000-0000000000aa',
  ref: 'P-214',
  kind: 'person',
  status: 'active',
  name: 'Maya Okafor',
  known_to: [
    { plugin: 'crm', name: 'CRM', state: 'disabled' },
    { plugin: 'web-analytics', name: 'Web Analytics', state: 'enabled' },
    { plugin: 'meetings', name: 'Meetings', state: 'enabled' },
  ],
  identifiers: [
    {
      kind: 'email',
      label: null,
      value: 'maya.okafor@northwind.example',
      primary: true,
      hidden: null,
      sources: [WEB, MEETINGS],
    },
    {
      kind: 'web-analytics.product_user',
      label: 'Product user',
      value: 'toucan:u_4812',
      primary: false,
      hidden: null,
      sources: [WEB],
    },
  ],
  relations: [
    {
      kind: 'works_at',
      target: { ref: 'C-12', name: 'Northwind Trading' },
      sources: [MEETINGS],
    },
  ],
  attributes: [],
  sections: [],
  people: [],
  accounts: [],
  merged_into: null,
  merges: [merge()],
  candidates: [
    { ref: 'P-301', name: 'Maya Okafor', evidence: ['same_email_match_key', 'same_name'] },
  ],
  can_merge: true,
  ...over,
});

const organization = (over: Partial<DirectoryPeek> = {}): DirectoryPeek => ({
  ...person(),
  ref: 'C-12',
  kind: 'organization',
  name: 'Northwind Trading',
  known_to: [
    { plugin: 'crm', name: 'CRM', state: 'disabled' },
    { plugin: 'revenue', name: 'Revenue Analytics', state: 'enabled' },
  ],
  identifiers: [
    {
      kind: 'domain',
      label: null,
      value: 'northwind.example',
      primary: true,
      hidden: null,
      sources: [CRM_OFF, MEETINGS],
    },
    {
      kind: 'revenue.stripe_customer',
      label: 'Stripe customer',
      value: 'acct_1:cus_Q8x71',
      primary: false,
      hidden: null,
      sources: [REVENUE],
    },
  ],
  relations: [],
  accounts: [{ value: 'toucan:ws_88', hidden: null, sources: [WEB], attributes: [] }],
  people: [
    { ref: 'P-214', name: 'Maya Okafor' },
    { ref: 'P-233', name: 'Tomas Brandt' },
  ],
  sections: [
    {
      id: 'revenue.billing',
      plugin: 'revenue',
      name: 'Revenue Analytics',
      title: 'Billing',
      available: true,
      fields: [
        { id: 'plan', label: 'Plan', value: { type: 'text', value: 'Team, 24 seats' } },
        { id: 'mrr', label: 'MRR', value: { type: 'money', minor: 64_000, currency: 'usd' } },
        { id: 'seats', label: 'Stripe customers', value: { type: 'number', value: 2 } },
        { id: 'since', label: 'Customer since', value: { type: 'date', value: '2026-10-02' } },
      ],
    },
  ],
  merges: [],
  candidates: [],
  ...over,
});

let answer: () => Response | Promise<Response>;
let reads = 0;
const server = setupServer(
  http.get('/api/v1/directory/:ref', () => {
    reads += 1;
    return answer();
  }),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  reads = 0;
});
afterEach(() => {
  server.resetHandlers();
  resetProjects();
});

const refused = (status: number) => () =>
  HttpResponse.json(
    { type: 'about:blank', title: 'Refused', status, code: 'x' },
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );

interface Options {
  role?: Role;
  resolved?: Partial<ResolvedRef>;
}

/** What the resolver says now; a test changes it to merge, delete or close the open contact. */
let resolution: (ref: string) => Partial<ResolvedRef>;

/** Opens `?peek=<ref>` of a contact the server sends to the panel. */
async function open(peek: DirectoryPeek, { role = 'admin', resolved = {} }: Options = {}) {
  resolution = () => resolved;
  const services = {
    ...createFixtureServices({ role }),
    refs: {
      resolve: (ref: string): Promise<ResolvedRef> =>
        Promise.resolve({
          ref,
          canonical_ref: ref,
          id: peek.id,
          module: 'directory',
          entity_type: peek.kind,
          title: peek.name ?? null,
          chip_state: null,
          state: 'active',
          url: `/?peek=${ref}`,
          ...resolution(ref),
        }),
    },
  };
  const app = await renderApp(`/tasks?peek=${peek.ref}`, { services });
  const drawer = await screen.findByRole('dialog');
  return { ...app, drawer, panel: within(drawer) };
}

const show = (peek: DirectoryPeek, options?: Options) => {
  answer = () => HttpResponse.json(peek);
  return open(peek, options);
};

type Panel = Awaited<ReturnType<typeof open>>['panel'];
const section = (panel: Panel, name: string): Promise<HTMLElement> =>
  panel.findByRole('region', { name });

const clean = async (drawer: HTMLElement) => {
  expect(await runAxe(drawer)).toEqual([]);
};

describe('the panel of a person', () => {
  it('shows who it is, who knows it and what they know, in the order of the mockup', async () => {
    const { drawer, panel } = await show(person());
    expect(await panel.findByRole('heading', { level: 2, name: 'Maya Okafor' })).toBeVisible();
    expect(await section(panel, 'Identifiers')).toBeVisible();
    expect(drawer).toHaveAccessibleName('Maya Okafor');
    const header = within(drawer.querySelector('[data-slot="drawer-header"]') as HTMLElement);
    expect(header.getByText('P-214')).toBeVisible();
    expect(header.getByText('Person')).toBeVisible();
    expect(header.queryByRole('link', { name: 'Open full page' })).toBeNull();
    expect(panel.getByText('Known to CRM, Web Analytics and Meetings · CRM is off')).toBeVisible();
    expect(panel.getAllByRole('heading', { level: 3 }).map((h) => h.textContent)).toEqual([
      'Identifiers',
      'Known to',
      'Merges',
      'Possible duplicates',
    ]);
    await clean(drawer);
  });

  it('puts the focus on the name', async () => {
    const { panel } = await show(person());
    const name = await panel.findByRole('heading', { level: 2, name: 'Maya Okafor' });
    await waitFor(() => {
      expect(name).toHaveFocus();
    });
  });

  it('names the plugins behind each identifier, and how and since when for an address', async () => {
    const { panel } = await show(person());
    const rows = within(await section(panel, 'Identifiers')).getAllByRole('listitem');
    const text = rows.map((row) => row.textContent);
    expect(text[0]).toContain('maya.okafor@northwind.example');
    expect(text[0]).toContain('Web Analyticsform, 3 Nov 2026');
    expect(text[0]).toContain('Meetingsguest, 12 Nov 2026');
    expect(text[1]).toBe('Product user toucan:u_4812Web Analytics');
    expect(text[2]).toBe('Works at C-12 Northwind TradingMeetings');
  });

  it('opens the organization in the same drawer', async () => {
    const { panel, router } = await show(person());
    const link = await panel.findByRole('link', { name: 'Northwind Trading' });
    expect(link).toHaveAttribute('href', '/r/C-12');
    await userEvent.setup().click(link);
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ peek: 'C-12' });
    });
  });

  describe('a plugin that is off', () => {
    /** Two projects: `alpha`, the page's own, and `beta`; each with or without the CRM. */
    const world = (crmInAlpha: boolean, crmInBeta: boolean) => {
      const project = (slug: string, name: string, crm: boolean) => ({
        ...mockBootstrap.projects[0],
        id: `p-${slug}`,
        slug,
        name,
        currency: 'USD',
        role: 'admin',
        modules: [{ id: 'crm', enabled: crm }],
      });
      initProjects({
        ...mockBootstrap,
        isolation: true,
        projects: [project('alpha', 'Alpha', crmInAlpha), project('beta', 'Beta', crmInBeta)],
      } as never);
      setCommittedSlug('alpha');
    };
    const of = (slug: string) => ({
      resolved: { project: { id: `p-${slug}`, slug, name: slug } },
    });
    const known = (crm = 'enabled') =>
      person({
        known_to: [
          { plugin: 'crm', name: 'CRM', state: crm },
          { plugin: 'meetings', name: 'Meetings', state: 'maintenance' },
          { plugin: 'web-analytics', name: 'Web Analytics', state: 'enabled' },
        ],
      });
    const marks = async (panel: Panel) =>
      within(await section(panel, 'Known to'))
        .getAllByRole('listitem')
        .map((row) => row.textContent);

    it('is marked, also when only the project of the contact switched it off', async () => {
      world(false, true);
      const { panel } = await show(known(), of('alpha'));
      expect(
        await panel.findByText(
          'Known to CRM, Meetings and Web Analytics · CRM is off · Meetings is off',
        ),
      ).toBeVisible();
      expect(await marks(panel)).toEqual(['CRM (off)', 'Meetings (off)', 'Web Analytics']);
    });

    it.each([
      ['off in its own project, on in that of the page', true, false, 'CRM (off)'],
      ['on in its own project, off in that of the page', false, true, 'CRM'],
    ])('follows the contact, not the page below: %s', async (_, alpha, beta, crm) => {
      world(alpha, beta);
      const { panel } = await show(known(), of('beta'));
      expect((await marks(panel))[0]).toBe(crm);
    });

    it.each([
      ['a project the reader does not have', of('gamma')],
      ['a project the resolver does not name', {}],
    ])('is what the instance says for %s', async (_, options) => {
      world(false, false);
      const { panel } = await show(known(), options);
      expect(await marks(panel)).toEqual(['CRM', 'Meetings (off)', 'Web Analytics']);
    });
  });

  it('shows what is hidden and what would open it, never a value', async () => {
    const hidden = (kind: string, label: string | null, needs: string[]) => ({
      kind,
      label,
      value: null,
      primary: false,
      hidden: { needs },
      sources: [REVENUE, source('acme-sync', 'Acme Sync', 'plugin', '2026-11-03T09:00:00Z')],
    });
    const { drawer, panel } = await show(
      person({
        identifiers: [
          hidden('email', null, ['revenue']),
          hidden('acme-sync.badge', 'Badge', ['analytics.pii', 'acme-sync:badges']),
        ],
        relations: [],
      }),
    );
    const rows = within(await section(panel, 'Identifiers')).getAllByRole('listitem');
    expect(rows.map((row) => row.textContent)).toEqual([
      'Email · hidden: needs access to Revenue data',
      'Badge · hidden: needs access to Analytics personal data or Acme Sync data',
    ]);
    await clean(drawer);
  });

  it('shows the key, and what would open the name, when the contact hides it', async () => {
    // The resolver may know the name through a rule of its own: the contact's answer decides.
    const { drawer, panel } = await show(
      person({ name: null, name_hidden: { needs: ['crm.pii', 'web-analytics:visitors'] } }),
      { resolved: { title: 'Maya Okafor' } },
    );
    expect(await panel.findByRole('heading', { level: 2, name: 'P-214' })).toBeVisible();
    expect(
      panel.getByText('Name · hidden: needs access to CRM personal data or Web Analytics data'),
    ).toBeVisible();
    expect(drawer).toHaveAccessibleName('P-214');
    // Nor in a label that only assistive technology reads.
    expect(drawer.getAttribute('aria-label')).not.toContain('Maya');
    await clean(drawer);
  });

  it('shows the key of a contact without a name, and hides nothing', async () => {
    const { panel } = await show(person({ name: null }), { resolved: { title: 'Maya Okafor' } });
    expect(await panel.findByRole('heading', { level: 2, name: 'P-214' })).toBeVisible();
    expect(panel.queryByText(/^Name · hidden/)).toBeNull();
  });

  it('says so when no plugin knows the contact any more', async () => {
    const { drawer, panel } = await show(
      person({ known_to: [], identifiers: [], relations: [], merges: [], candidates: [] }),
    );
    expect(await panel.findByText('No plugin knows this contact any more')).toBeVisible();
    expect(await section(panel, 'Identifiers')).toHaveTextContent('None');
    expect(await section(panel, 'Merges')).toHaveTextContent('No merges');
    expect(await section(panel, 'Possible duplicates')).toHaveTextContent('None');
    expect(panel.queryByRole('region', { name: 'Known to' })).toBeNull();
    await clean(drawer);
  });

  it('shows the fields plugins added, each as its type reads', async () => {
    const field = (
      label: string,
      type: string,
      value: unknown,
      hidden: { needs: string[] } | null = null,
    ) => ({
      key: `acme-sync.${label.toLowerCase()}`,
      label,
      type,
      value,
      hidden,
      source: source('acme-sync', 'Acme Sync', 'plugin', '2026-11-03T09:00:00Z'),
    });
    const { drawer, panel } = await show(
      person({
        attributes: [
          field('Region', 'select', 'North'),
          field('Topics', 'multi_select', ['Testing', 'CI']),
          field('Renewal', 'date', '2027-02-26'),
          field('Champion', 'checkbox', true),
          field('Owner', 'user', 'u-nadia'),
          field('Follow-up', 'ref', 'T-205'),
          field('Profile', 'url', 'https://directory.example/maya'),
          field('Score', 'number', 7),
          field('Salary', 'text', null, { needs: ['acme-sync:pay'] }),
        ],
      }),
    );
    const details = within(await section(panel, 'Details'));
    expect(details.getAllByRole('listitem').map((row) => row.textContent)).toEqual([
      'Region NorthAcme Sync',
      'Topics Testing, CIAcme Sync',
      'Renewal 26 Feb 2027Acme Sync',
      'Champion YesAcme Sync',
      'Owner Person u-nadiaAcme Sync',
      'Follow-up T-205Acme Sync',
      'Profile https://directory.example/mayaAcme Sync',
      'Score 7Acme Sync',
      'Salary · hidden: needs access to Acme Sync data',
    ]);
    expect(details.getByRole('link', { name: 'https://directory.example/maya' })).toHaveAttribute(
      'rel',
      'noreferrer',
    );
    await clean(drawer);
  });
});

describe('the panel of an organization', () => {
  it('adds the product accounts, the people and the sections of the plugins', async () => {
    const { drawer, panel } = await show(organization());
    expect(await section(panel, 'Product account')).toHaveTextContent('toucan:ws_88Web Analytics');
    expect(within(drawer).getByText('Organization')).toBeVisible();
    expect(panel.getAllByRole('heading', { level: 3 }).map((h) => h.textContent)).toEqual([
      'Identifiers',
      'Product account',
      'People known',
      'Known to',
      'Merges',
      'Possible duplicates',
      'Billing (Revenue Analytics)',
    ]);
    const rows = within(await section(panel, 'Identifiers')).getAllByRole('listitem');
    expect(rows.map((row) => row.textContent)).toEqual([
      'northwind.exampleCRM (off)Meetings',
      'Stripe customer acct_1:cus_Q8x71Revenue Analytics',
    ]);
    expect(
      within(await section(panel, 'People known'))
        .getAllByRole('link')
        .map((link) => [link.textContent, link.getAttribute('href')]),
    ).toEqual([
      ['P-214 Maya Okafor', '/r/P-214'],
      ['P-233 Tomas Brandt', '/r/P-233'],
    ]);
    const billing = await section(panel, 'Billing (Revenue Analytics)');
    expect([...billing.querySelectorAll('dt')].map((e) => e.textContent)).toEqual([
      'Plan',
      'MRR',
      'Stripe customers',
      'Customer since',
    ]);
    expect([...billing.querySelectorAll('dd')].map((e) => e.textContent)).toEqual([
      'Team, 24 seats',
      'USD 640',
      '2',
      '2 Oct 2026',
    ]);
    await clean(drawer);
  });

  it('says that a section could not be loaded', async () => {
    const [billing] = organization().sections;
    const { drawer, panel } = await show(
      organization({ sections: [{ ...billing, available: false, fields: [] }] as never }),
    );
    expect(await section(panel, 'Billing (Revenue Analytics)')).toHaveTextContent(
      'Billing could not be loaded',
    );
    expect(await section(panel, 'Identifiers')).toBeVisible();
    await clean(drawer);
  });

  it('shows the fields of an account under it', async () => {
    const { panel } = await show(
      organization({
        accounts: [
          {
            value: 'toucan:ws_88',
            hidden: null,
            sources: [WEB],
            attributes: [
              {
                key: 'acme-sync.tier',
                label: 'Tier',
                type: 'text',
                value: 'Gold',
                hidden: null,
                source: source('acme-sync', 'Acme Sync', 'plugin', '2026-11-03T09:00:00Z'),
              },
            ],
          },
          { value: null, hidden: { needs: ['analytics.pii'] }, sources: [WEB], attributes: [] },
        ],
      }),
    );
    const rows = within(await section(panel, 'Product accounts')).getAllByRole('listitem');
    expect(rows.map((row) => row.textContent)).toEqual([
      'toucan:ws_88Web Analytics',
      'Tier GoldAcme Sync',
      'Product account · hidden: needs access to Analytics personal data',
    ]);
  });
});

describe('what an administrator and a member see of merges', () => {
  it('shows an administrator the merge with Undo, and the duplicates with a reason', async () => {
    const user = userEvent.setup();
    const { panel } = await show(
      person({
        merges: [
          merge(),
          merge({
            merge_id: 'b',
            from: { ref: 'P-9', name: null },
            undo_until: new Date(Date.now() - DAY).toISOString(),
          }),
        ],
        candidates: [
          { ref: 'P-301', name: 'Maya Okafor', evidence: ['same_email_match_key', 'same_name'] },
          { ref: 'P-302', name: 'Maya Okafor', evidence: ['same_organization_and_name'] },
          { ref: 'P-303', name: 'Maya Okafor', evidence: ['same_name'] },
        ],
      }),
    );
    const merges = within(await section(panel, 'Merges'));
    expect(merges.getByText(/P-219/).closest('[role="listitem"], li')?.textContent).toMatch(
      /^P-219 Maya O\. was merged into this person on 28 Nov 2026 by Person u-nadiaUndo possible until .*Undo$/,
    );
    expect(merges.getAllByRole('button', { name: /^Undo/ })).toHaveLength(1);
    const duplicates = within(await section(panel, 'Possible duplicates')).getAllByRole('listitem');
    expect(duplicates.map((row) => row.textContent)).toEqual([
      'P-301 Maya Okafor · same addressReview merge…',
      'P-302 Maya Okafor · same organization and nameReview merge…',
      'P-303 Maya Okafor · same nameReview merge…',
    ]);
    expect(panel.queryByText('Only admins can merge or undo merges.')).toBeNull();
    await user.click(merges.getByRole('button', { name: /^Undo/ }));
    expect(await screen.findByRole('dialog', { name: 'Undo this merge?' })).toBeVisible();
  });

  it('shows a member the merge without Undo, and no duplicates', async () => {
    const { drawer, panel } = await show(
      person({ merges: [merge({ undo_until: null })], candidates: null, can_merge: false }),
      { role: 'member' },
    );
    expect(await section(panel, 'Merges')).toHaveTextContent(
      'P-219 Maya O. was merged into this person on 28 Nov 2026',
    );
    expect(panel.queryByText(/Undo possible/)).toBeNull();
    expect(panel.queryByRole('button', { name: /Undo|Review merge/ })).toBeNull();
    expect(panel.queryByRole('region', { name: 'Possible duplicates' })).toBeNull();
    expect(panel.getByText('Only admins can merge or undo merges.')).toBeVisible();
    await clean(drawer);
  });

  it('moves to the survivor when somebody merged the open contact away', async () => {
    const { panel, router, queryClient } = await show(person());
    await section(panel, 'Identifiers');
    resolution = (ref) =>
      ref === 'P-214' ? { state: 'merged', title: null, url: null, canonical_ref: 'P-301' } : {};
    answer = () =>
      HttpResponse.json(
        person({
          status: 'merged',
          merged_into: {
            merge_id: 'm',
            ref: 'P-301',
            name: 'Maya Okafor',
            at: '2026-12-01T10:00:00Z',
            by: 'u-nadia',
            undo_until: later,
          },
        }),
      );
    await act(() => queryClient.invalidateQueries({ queryKey: entityKey('shell', 'P-214') }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ peek: 'P-301' });
    });
  });
});

describe('the states around the panel', () => {
  it('has the name at once while the rest loads', async () => {
    answer = () => new Promise<Response>(() => undefined);
    const { drawer, panel } = await open(person());
    expect(await panel.findByRole('heading', { level: 2, name: 'Maya Okafor' })).toBeVisible();
    expect(await panel.findByText('Loading…')).toBeVisible();
    await clean(drawer);
  });

  it('reads the contact again each time it opens, and shows the last answer meanwhile', async () => {
    const { panel, router } = await show(organization());
    await section(panel, 'Billing (Revenue Analytics)');
    const before = reads;
    await act(() => router.navigate({ to: '/tasks', search: {} as never }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    // The sections of the plugins have no event of their own.
    const [billing] = organization().sections;
    const plan = { id: 'plan', label: 'Plan', value: { type: 'text', value: 'Business' } };
    let arrive: () => void = () => undefined;
    const arrived = new Promise<void>((resolve) => {
      arrive = resolve;
    });
    answer = async () => {
      await arrived;
      return HttpResponse.json(
        organization({ sections: [{ ...billing, fields: [plan] }] as never }),
      );
    };
    await act(() => router.navigate({ to: '/tasks', search: { peek: 'C-12' } as never }));
    const again = within(await screen.findByRole('dialog', { name: 'Northwind Trading' }));
    expect(await section(again, 'Billing (Revenue Analytics)')).toHaveTextContent('Team, 24 seats');
    expect(again.queryByText('Loading…')).toBeNull();
    await waitFor(() => {
      expect(reads).toBe(before + 1);
    });
    arrive();
    await waitFor(() => {
      expect(again.getByRole('region', { name: 'Billing (Revenue Analytics)' })).toHaveTextContent(
        'Business',
      );
    });
  });

  it('says that it could not load, and reads again on Retry', async () => {
    answer = refused(400);
    const { drawer, panel } = await open(person());
    expect(await panel.findByRole('alert')).toHaveTextContent('Could not load this item.');
    await clean(drawer);
    answer = () => HttpResponse.json(person());
    await userEvent.setup().click(panel.getByRole('button', { name: 'Retry' }));
    expect(await section(panel, 'Identifiers')).toBeVisible();
    expect(panel.queryByRole('alert')).toBeNull();
  });

  it('shows nothing of a contact the reader lost while it was open', async () => {
    const { drawer, panel, queryClient } = await show(person());
    await section(panel, 'Identifiers');
    answer = refused(404);
    resolution = () => ({ state: 'restricted', title: null, url: null });
    await act(() => queryClient.invalidateQueries({ queryKey: entityKey('shell', 'P-214') }));
    expect(
      await panel.findByRole('heading', { level: 2, name: 'P-214 · no access' }),
    ).toBeVisible();
    expect(drawer).not.toHaveTextContent(/Maya|northwind/);
    await clean(drawer);
  });

  it('says "Not found" when the read finds nothing, and does not ask again and again', async () => {
    answer = refused(404);
    const { drawer, panel } = await open(person());
    expect(await panel.findByRole('heading', { level: 2, name: 'Not found' })).toBeVisible();
    await new Promise((r) => setTimeout(r, 50));
    expect(reads).toBe(1);
    await clean(drawer);
  });

  it.each([
    ['restricted', 'P-214 · no access'],
    ['deleted', 'P-214 · deleted'],
    ['unavailable', 'Not found'],
  ] as const)(
    "shows the drawer's own view for a %s contact and does not read it",
    async (state, title) => {
      const { drawer, panel } = await show(person(), {
        role: 'member',
        resolved: { state, title: null, url: null },
      });
      expect(await panel.findByRole('heading', { level: 2, name: title })).toBeVisible();
      // A module id is not a name.
      expect(drawer).not.toHaveTextContent(/directory/);
      expect(reads).toBe(0);
      await clean(drawer);
    },
  );
});
