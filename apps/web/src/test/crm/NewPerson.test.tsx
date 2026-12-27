import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { describe, expect, it } from 'vitest';
import { mockCrm } from '@/mocks/crm';
import { open, server, setupCrmWorld, writesTo } from './harness';

setupCrmWorld();

const dialogOf = () => screen.findByRole('dialog', { name: 'New person' });

describe('New person (CRM)', { timeout: 20_000 }, () => {
  it('is offered next to New company on the Contacts tab only', async () => {
    await open('/crm/people');
    expect(await screen.findByRole('button', { name: 'New person' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'New company' })).toBeVisible();
  });

  it('creates a person with no company through the people route, with the current project', async () => {
    const user = userEvent.setup();
    await open('/crm/people');
    await user.click(await screen.findByRole('button', { name: 'New person' }));
    const dialog = within(await dialogOf());
    expect(dialog.getByRole('textbox', { name: 'Full name' })).toHaveAttribute(
      'placeholder',
      'Full name',
    );
    await user.type(dialog.getByRole('textbox', { name: 'Full name' }), 'Mara Example');
    await user.type(dialog.getByRole('textbox', { name: 'Email' }), 'mara@example.example');
    await user.click(dialog.getByRole('button', { name: 'Add person' }));
    await waitFor(() => {
      expect(writesTo('/people')).toHaveLength(1);
    });
    expect(writesTo('/people')[0]?.body).toMatchObject({
      full_name: 'Mara Example',
      emails: [{ email: 'mara@example.example', primary: true }],
    });
    expect(writesTo('/contacts')).toHaveLength(0);
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'New person' })).toBeNull();
    });
    expect(await screen.findByText('Mara Example added')).toBeVisible();
    // The list refreshed: the new person is in the Contacts table.
    expect(await screen.findByText('Mara Example')).toBeVisible();
  });

  it('adds a contact from a company with the company preset, in one contacts call', async () => {
    const user = userEvent.setup();
    await open('/crm?peek=C-1');
    const drawer = within(await screen.findByRole('dialog', { name: 'Kestrel Robotics' }));
    await user.click(await drawer.findByRole('button', { name: 'Add contact' }));
    const dialog = within(await dialogOf());
    expect(dialog.getByRole('button', { name: 'Company: Kestrel Robotics' })).toBeVisible();
    await user.type(dialog.getByRole('textbox', { name: 'Full name' }), 'Nils Example');
    await user.click(dialog.getByRole('button', { name: 'Add person' }));
    await waitFor(() => {
      expect(writesTo('/companies/C-1/contacts')).toHaveLength(1);
    });
    expect(writesTo('/companies/C-1/contacts')[0]?.body).toMatchObject({
      person: { full_name: 'Nils Example' },
    });
    expect(writesTo('/people')).toHaveLength(0);
    expect(await drawer.findByText('Nils Example')).toBeVisible();
  });

  it('answers a duplicate email with the held-email message and keeps the dialog open', async () => {
    const user = userEvent.setup();
    const held = mockCrm.persons.find((p) => p.emails.length > 0)?.emails[0]?.email ?? '';
    expect(held).not.toBe('');
    await open('/crm/people');
    await user.click(await screen.findByRole('button', { name: 'New person' }));
    const dialog = within(await dialogOf());
    await user.type(dialog.getByRole('textbox', { name: 'Full name' }), 'Twin Example');
    await user.type(dialog.getByRole('textbox', { name: 'Email' }), held);
    await user.click(dialog.getByRole('button', { name: 'Add person' }));
    expect(await dialog.findByText('A person with this email already exists.')).toBeVisible();
  });

  it('asks for a name before sending anything', async () => {
    const user = userEvent.setup();
    await open('/crm/people');
    await user.click(await screen.findByRole('button', { name: 'New person' }));
    const dialog = within(await dialogOf());
    await user.click(dialog.getByRole('button', { name: 'Add person' }));
    expect(await dialog.findByText('Add the full name.')).toBeVisible();
    expect(writesTo('/people')).toHaveLength(0);
  });

  it('says so when the email is refused for lack of access to personal data', async () => {
    const user = userEvent.setup();
    server.use(
      http.post('/api/v1/people', () =>
        HttpResponse.json(
          { status: 403, code: 'forbidden', title: 'Forbidden' },
          { status: 403, headers: { 'content-type': 'application/problem+json' } },
        ),
      ),
    );
    await open('/crm/people');
    await user.click(await screen.findByRole('button', { name: 'New person' }));
    const dialog = within(await dialogOf());
    await user.type(dialog.getByRole('textbox', { name: 'Full name' }), 'Mara Example');
    await user.type(dialog.getByRole('textbox', { name: 'Email' }), 'mara@example.example');
    await user.click(dialog.getByRole('button', { name: 'Add person' }));
    expect(await dialog.findByText(/needs access to personal data/)).toBeVisible();
  });

  it('keeps the request key while the first request is still running', async () => {
    const user = userEvent.setup();
    const keys: (string | null)[] = [];
    let calls = 0;
    server.use(
      http.post('/api/v1/people', ({ request }) => {
        keys.push(request.headers.get('Idempotency-Key'));
        calls += 1;
        return calls === 1
          ? HttpResponse.json(
              { status: 409, code: 'idempotency_in_progress', title: 'In progress' },
              { status: 409, headers: { 'content-type': 'application/problem+json' } },
            )
          : HttpResponse.json({ status: 500, code: 'internal', title: 'x' }, { status: 500 });
      }),
    );
    await open('/crm/people');
    await user.click(await screen.findByRole('button', { name: 'New person' }));
    const dialog = within(await dialogOf());
    await user.type(dialog.getByRole('textbox', { name: 'Full name' }), 'Mara Example');
    await user.click(dialog.getByRole('button', { name: 'Add person' }));
    expect(
      await dialog.findByText('Still adding this person. Try again in a moment.'),
    ).toBeVisible();
    expect(dialog.queryByText('A person with this email already exists.')).toBeNull();
    await user.click(dialog.getByRole('button', { name: 'Add person' }));
    await waitFor(() => {
      expect(keys).toHaveLength(2);
    });
    expect(keys[1]).toBe(keys[0]);
  });
});
