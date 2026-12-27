import { cleanup, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { BASE, lead } from './lead-test-kit';
import { problem } from './page-test-kit';
import { installServer, makeCampaign, renderWithQuery, requestsTo, respondWith } from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.sdkMock(await importOriginal<Record<string, unknown>>());
});

const { AddLeadDialog } = await import('./AddLeadDialog');

installServer();
afterEach(cleanup);

const campaign = makeCampaign('MC-1');

const PEOPLE = {
  items: [{ key: 'P-7', full_name: 'Dana Whitfield', company: { name: 'Northwind Example' } }],
  next_cursor: null,
};

/** The people search answers; `write` answers the manual link. */
const serve = (write: () => { status?: number; body?: unknown }) => {
  respondWith((request) => {
    if (request.method === 'GET' && request.path === '/api/v1/people') return { body: PEOPLE };
    if (request.method === 'POST' && request.path === `${BASE}/leads`) return write();
    return { status: 404, body: {} };
  });
};

async function fill(user: ReturnType<typeof userEvent.setup>) {
  await user.type(await screen.findByRole('combobox', { name: 'CRM person' }), 'Dana');
  await user.click(await screen.findByRole('option', { name: /Dana Whitfield/ }));
}

function mount() {
  const onOpenChange = vi.fn();
  renderWithQuery(<AddLeadDialog campaign={campaign} open onOpenChange={onOpenChange} />);
  return onOpenChange;
}

describe('AddLeadDialog', () => {
  it('needs a person picked by name and evidence before the button is on', async () => {
    serve(() => ({ status: 201, body: lead('P-7', 'Dana Whitfield') }));
    mount();
    const user = userEvent.setup();
    const button = await screen.findByRole<HTMLButtonElement>('button', { name: 'Link person' });
    expect(button.disabled).toBe(true);
    await fill(user);
    expect(button.disabled).toBe(true);
    await user.type(screen.getByRole('textbox', { name: /What you saw/ }), '  ');
    expect(button.disabled).toBe(true);
    await user.type(screen.getByRole('textbox', { name: /What you saw/ }), 'Asked about pricing');
    expect(button.disabled).toBe(false);
  });

  it('posts the key of the picked person with the evidence it has, then closes', async () => {
    serve(() => ({ status: 201, body: lead('P-7', 'Dana Whitfield') }));
    const onOpenChange = mount();
    const user = userEvent.setup();
    await fill(user);
    await user.type(
      screen.getByRole('textbox', { name: 'Link' }),
      'https://notes.acme.example/meetup',
    );
    await user.click(screen.getByRole('button', { name: 'Link person' }));
    await waitFor(() => {
      expect(onOpenChange).toHaveBeenCalledWith(false);
    });
    const posts = requestsTo('POST', `${BASE}/leads`);
    expect(posts).toHaveLength(1);
    expect(posts[0]?.body).toEqual({
      person_key: 'P-7',
      evidence: { url: 'https://notes.acme.example/meetup' },
    });
  });

  it('shows the lead_exists words on a 409 and stays open', async () => {
    serve(() => problem(409, 'campaigns.lead_exists'));
    const onOpenChange = mount();
    const user = userEvent.setup();
    await fill(user);
    await user.type(screen.getByRole('textbox', { name: /What you saw/ }), 'Asked about pricing');
    await user.click(screen.getByRole('button', { name: 'Link person' }));
    expect((await screen.findByRole('alert')).textContent).toBe(
      'This person already has an active manual link to this campaign.',
    );
    expect(onOpenChange).not.toHaveBeenCalledWith(false);
  });

  it('shows the evidence_required words when the server refuses empty evidence', async () => {
    serve(() => problem(422, 'campaigns.evidence_required'));
    mount();
    const user = userEvent.setup();
    await fill(user);
    await user.type(screen.getByRole('textbox', { name: 'Quote' }), 'x');
    await user.click(screen.getByRole('button', { name: 'Link person' }));
    expect((await screen.findByRole('alert')).textContent).toBe(
      'A manual link needs evidence: what you saw, a quote or a link.',
    );
  });
});
