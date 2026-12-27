import { screen, waitFor, within, type BoundFunctions, type queries } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockCrm } from '@/mocks/crm';
import { seedMockCrmMergeProposal, seedMockCrmProposals } from '@/mocks/review';
import { open, server, setupCrmWorld, writesTo } from './harness';

setupCrmWorld();

const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-/;
const MEMBER = { user: 1 };

const searchOf = (view: Awaited<ReturnType<typeof open>>) =>
  (view.router.state.location.search as { peek?: string }).peek;

/** Opens "Merge into…" from the menu named `menu` inside `scope`. */
async function openMerge(scope: BoundFunctions<typeof queries>, menu: string) {
  const user = userEvent.setup();
  await user.click(await scope.findByRole('button', { name: menu }));
  await user.click(await screen.findByRole('menuitem', { name: 'Merge into…' }));
  return user;
}

/** Step 1: finds the survivor by `text` and picks it. */
async function pick(
  user: ReturnType<typeof userEvent.setup>,
  label: string,
  text: string,
  name: string,
) {
  const dialog = within(await screen.findByRole('dialog', { name: /^Merge .* into…$/ }));
  await user.type(dialog.getByRole('textbox', { name: label }), text);
  await user.click(await dialog.findByRole('button', { name: new RegExp(name) }));
  return within(await screen.findByRole('dialog', { name: /^Merge .* into .*/ }));
}

describe('Merge menu (D21)', { timeout: 20_000 }, () => {
  it('is in the company drawer for an admin and not for a member', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    expect(await drawer.findByRole('button', { name: 'Company actions' })).toBeVisible();
  });

  it('is absent from the company drawer and the person page for a member, and the company page keeps only its copy items', async () => {
    const drawer = await open('/crm?peek=C-1', MEMBER);
    const peek = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    await peek.findByRole('button', { name: /^Stage: / });
    expect(peek.queryByRole('button', { name: 'Company actions' })).toBeNull();
    drawer.unmount();

    const page = await open('/crm/companies/C-1', MEMBER);
    await screen.findByRole('heading', { name: 'Kestrel Robotics' });
    // The page's menu has its copy items for everyone, but not the merge.
    await userEvent.click(await screen.findByRole('button', { name: 'Company actions' }));
    expect(await screen.findByRole('menuitem', { name: 'Copy link' })).toBeVisible();
    expect(screen.queryByRole('menuitem', { name: 'Merge into…' })).toBeNull();
    page.unmount();

    await open('/crm/people/P-1', MEMBER);
    await screen.findByRole('heading', { name: 'Jonas Weber' });
    expect(screen.queryByRole('button', { name: 'Person actions' })).toBeNull();
  });

  it('is on the company page and the person page for an admin', async () => {
    const page = await open('/crm/companies/C-1');
    expect(await screen.findByRole('button', { name: 'Company actions' })).toBeVisible();
    page.unmount();
    await open('/crm/people/P-1');
    expect(await screen.findByRole('button', { name: 'Person actions' })).toBeVisible();
  });
});

describe('Merge dialog (D22)', { timeout: 30_000 }, () => {
  it('picks the survivor by name, never offering the record itself, and shows names only', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    const user = await openMerge(drawer, 'Company actions');
    const dialog = within(
      await screen.findByRole('dialog', { name: 'Merge Kestrel Robotics into…' }),
    );
    await user.type(dialog.getByRole('textbox', { name: 'Find company' }), 'e');
    expect(await dialog.findByRole('button', { name: /Tessellate AI/ })).toBeVisible();
    expect(dialog.queryByRole('button', { name: /Kestrel Robotics/ })).toBeNull();
    expect(document.body.textContent).not.toMatch(UUID);
  });

  it('shows only the differing fields with the preview defaults and the deal choice', async () => {
    await open('/crm?peek=C-1');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    const user = await openMerge(drawer, 'Company actions');
    const review = await pick(user, 'Find company', 'Tess', 'Tessellate AI');
    expect(await review.findByText(/will be merged into Tessellate AI/)).toBeVisible();
    // Differing fields are there with their defaults: the survivor's, unless it has no value.
    const name = review.getByRole('radiogroup', { name: 'Name' });
    expect(within(name).getByRole('radio', { name: 'Tessellate AI' })).toBeChecked();
    expect(within(name).getByRole('radio', { name: 'Kestrel Robotics' })).not.toBeChecked();
    const owner = review.getByRole('radiogroup', { name: 'Owner' });
    expect(within(owner).getByRole('radio', { name: 'Tom Becker' })).toBeChecked();
    // Languages is the same on both sides: no row.
    expect(review.queryByRole('radiogroup', { name: 'Languages' })).toBeNull();
    // Both companies have an open deal: the survivor's is the default.
    const deal = review.getByRole('radiogroup', { name: 'Open deal' });
    expect(within(deal).getByRole('radio', { name: /Tessellate AI.*Inbound/ })).toBeChecked();
    expect(
      within(deal).getByRole('radio', { name: /Kestrel Robotics.*Inbound/ }),
    ).not.toBeChecked();
    expect(review.getByText(/What moves/)).toHaveTextContent(/1 domain/);
    // Header and footer stay put: the Merge button is outside the scrolling body.
    const body = review.getByText(/What moves/).closest('[data-slot="dialog-body"]');
    expect(body).toHaveClass('overflow-y-auto');
    expect(body?.contains(review.getByRole('button', { name: 'Merge' }))).toBe(false);
    expect(document.body.textContent).not.toMatch(UUID);
  });

  it('sends the chosen fields and the deal survivor, then closes, toasts and opens the survivor (drawer)', async () => {
    const view = await open('/crm?peek=C-1');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    const user = await openMerge(drawer, 'Company actions');
    const review = await pick(user, 'Find company', 'Tess', 'Tessellate AI');
    const source = await review.findByRole('radiogroup', { name: 'Source' });
    await user.click(within(source).getByRole('radio', { name: 'Signup from /pricing' }));
    const deal = review.getByRole('radiogroup', { name: 'Open deal' });
    await user.click(within(deal).getByRole('radio', { name: /Kestrel Robotics.*Inbound/ }));
    await user.click(review.getByRole('button', { name: 'Merge' }));

    await waitFor(() => {
      expect(writesTo(':merge')).toHaveLength(1);
    });
    const sent = writesTo(':merge')[0];
    expect(sent?.path).toBe('/api/v1/companies/C-1:merge');
    expect(sent?.body).toMatchObject({
      into: 'C-2',
      fields: { source: 'loser', name: 'survivor' },
      deal_survivors: [{ pipeline: 'sales', deal: 'D-1' }],
    });
    expect(await screen.findByText('Merged into Tessellate AI')).toBeVisible();
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: /^Merge / })).toBeNull();
    });
    await waitFor(() => {
      expect(searchOf(view)).toBe('C-2');
    });
    expect(view.router.history.length).toBe(1);
    expect(await screen.findByRole('dialog', { name: 'Tessellate AI' })).toBeVisible();
  });

  it('navigates the page to the survivor on success', async () => {
    const view = await open('/crm/companies/C-1');
    const user = await openMerge(within(document.body), 'Company actions');
    const review = await pick(user, 'Find company', 'Tess', 'Tessellate AI');
    await user.click(await review.findByRole('button', { name: 'Merge' }));
    await waitFor(() => {
      expect(view.router.state.location.pathname).toBe('/crm/companies/C-2');
    });
    expect(await screen.findByRole('heading', { name: 'Tessellate AI' })).toBeVisible();
    expect(await screen.findByText('Merged into Tessellate AI')).toBeVisible();
  });

  it('merges a person from the person page', async () => {
    const view = await open('/crm/people/P-1');
    const user = await openMerge(within(document.body), 'Person actions');
    const review = await pick(user, 'Find person', 'Lea', 'Lea Moreau');
    expect(await review.findByText(/will be merged into Lea Moreau/)).toBeVisible();
    await user.click(review.getByRole('button', { name: 'Merge' }));
    await waitFor(() => {
      expect(view.router.state.location.pathname).toBe('/crm/people/P-2');
    });
    expect(writesTo(':merge')[0]?.path).toBe('/api/v1/people/P-1:merge');
    expect(await screen.findByRole('heading', { name: 'Lea Moreau' })).toBeVisible();
    expect(await screen.findByText('Merged into Lea Moreau')).toBeVisible();
  });

  it('says why a merge is blocked, in words, and offers no Merge', async () => {
    server.use(
      http.get('/api/v1/companies/:key/merge-preview', () =>
        HttpResponse.json({
          from: { key: 'C-1', name: 'Kestrel Robotics' },
          into: { key: 'C-2', name: 'Tessellate AI' },
          fields: [],
          deal_conflicts: [],
          moves: {},
          blocked: {
            code: 'acl_mismatch',
            message: 'These companies are visible to different people.',
          },
        }),
      ),
    );
    await open('/crm/companies/C-1');
    const user = await openMerge(within(document.body), 'Company actions');
    const review = await pick(user, 'Find company', 'Tess', 'Tessellate AI');
    expect(await review.findByRole('alert')).toHaveTextContent(
      'These companies are visible to different people.',
    );
    expect(review.queryByText(/acl_mismatch/)).toBeNull();
    expect(review.queryByRole('button', { name: 'Merge' })).toBeNull();
  });

  it('answers a 409 in words, never with its code', async () => {
    await open('/crm/companies/C-1');
    const user = await openMerge(within(document.body), 'Company actions');
    const review = await pick(user, 'Find company', 'Tess', 'Tessellate AI');
    const merge = await review.findByRole('button', { name: 'Merge' });
    mockCrm.failNext = { status: 409, code: 'conflict', extra: { reason: 'acl_mismatch' } };
    await user.click(merge);
    const alert = await review.findByRole('alert');
    expect(alert).toHaveTextContent(/different people|different access|cannot be merged/i);
    expect(alert).not.toHaveTextContent(/acl_mismatch|conflict/);
    expect(screen.getByRole('dialog', { name: /^Merge / })).toBeVisible();
  });
});

describe('Merged keys on the full pages (D23)', { timeout: 20_000 }, () => {
  it('opens a merged company on its survivor with a notice', async () => {
    const c1 = mockCrm.companies.find((c) => c.key === 'C-1');
    if (!c1) throw new Error('no C-1');
    c1.status = 'merged';
    c1.mergedInto = 'C-2';
    const view = await open('/crm/companies/C-1');
    await waitFor(() => {
      expect(view.router.state.location.pathname).toBe('/crm/companies/C-2');
    });
    expect(await screen.findByRole('heading', { name: 'Tessellate AI' })).toBeVisible();
    expect(await screen.findByText('C-1 was merged into this company')).toBeVisible();
  });

  it('opens a merged deal on the surviving deal', async () => {
    const d1 = mockCrm.deals.find((d) => d.key === 'D-1');
    if (!d1) throw new Error('no D-1');
    d1.status = 'merged';
    d1.mergedInto = 'D-2';
    const view = await open('/crm/deals/D-1');
    await waitFor(() => {
      expect(view.router.state.location.pathname).toBe('/crm/deals/D-2');
    });
    expect(await screen.findByRole('heading', { name: 'Tessellate AI' })).toBeVisible();
    expect(await screen.findByText('D-1 was merged into this deal')).toBeVisible();
  });

  it('opens a merged person on the survivor with a notice', async () => {
    const p1 = mockCrm.persons.find((p) => p.key === 'P-1');
    if (!p1) throw new Error('no P-1');
    p1.mergedInto = 'P-2';
    const view = await open('/crm/people/P-1');
    await waitFor(() => {
      expect(view.router.state.location.pathname).toBe('/crm/people/P-2');
    });
    expect(await screen.findByRole('heading', { name: 'Lea Moreau' })).toBeVisible();
    expect(await screen.findByText('P-1 was merged into this person')).toBeVisible();
  });
});

describe('crm.merge in the review queue (D24)', { timeout: 20_000 }, () => {
  it('shows who merges into whom, the field choices and no ids', async () => {
    seedMockCrmProposals();
    seedMockCrmMergeProposal();
    await open('/inbox/review?item=PC-22');
    const detail = within(await screen.findByRole('region', { name: 'Proposal detail' }));
    const merge = within(await detail.findByRole('region', { name: 'Merge' }));
    expect(await merge.findByText(/^Merge$/)).toBeVisible();
    // The sentence "Merge <loser> into <survivor>": the first two chips, then the choices.
    const links = (await merge.findAllByRole('link')).map((l) => l.getAttribute('href'));
    expect(links.slice(0, 2)).toEqual(['/r/C-2', '/r/C-1']);
    const choices = within(merge.getByRole('list', { name: 'Field choices' }));
    const items = choices.getAllByRole('listitem');
    expect(items).toHaveLength(2);
    expect(items[0]).toHaveTextContent('Source');
    expect(items[0]).toHaveTextContent('Tessellate AI');
    expect(items[1]).toHaveTextContent('Seats');
    expect(items[1]).toHaveTextContent('Kestrel Robotics');
    expect(merge.getByText(/into/)).toBeVisible();
    expect(document.body.textContent).not.toMatch(UUID);
  });

  it('names the deal that survives and the one merged away, with their stages', async () => {
    seedMockCrmProposals();
    seedMockCrmMergeProposal();
    await open('/inbox/review?item=PC-22');
    const detail = within(await screen.findByRole('region', { name: 'Proposal detail' }));
    const merge = within(await detail.findByRole('region', { name: 'Merge' }));
    const deal = within(await merge.findByRole('list', { name: 'Deal choices' }));
    const row = deal.getAllByRole('listitem')[0] as HTMLElement;
    expect(row).toHaveTextContent(/Open dealkeepsD-1\(Inbound\)·merges awayD-2\(Demo\)/);
    expect(
      within(row)
        .getAllByRole('link')
        .map((l) => l.getAttribute('href')),
    ).toEqual(['/r/D-1', '/r/D-2']);
    expect(document.body.textContent).not.toMatch(UUID);
  });

  it('reads differently when the other deal is kept', async () => {
    seedMockCrmProposals();
    seedMockCrmMergeProposal('survivor', 22);
    seedMockCrmMergeProposal('loser', 23);
    await open('/inbox/review?item=PC-23');
    const detail = within(await screen.findByRole('region', { name: 'Proposal detail' }));
    const merge = within(await detail.findByRole('region', { name: 'Merge' }));
    const deal = within(await merge.findByRole('list', { name: 'Deal choices' }));
    const row = deal.getAllByRole('listitem')[0] as HTMLElement;
    expect(row).toHaveTextContent(/Open dealkeepsD-2\(Demo\)·merges awayD-1\(Inbound\)/);
    expect(
      within(row)
        .getAllByRole('link')
        .map((l) => l.getAttribute('href')),
    ).toEqual(['/r/D-2', '/r/D-1']);
  });
});
