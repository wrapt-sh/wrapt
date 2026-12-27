import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { cleanup, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useState } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { takeNotifications } from '@/data/notify';
import { ComposeEmailDialog } from './ComposeEmailDialog';
import { hasDraft } from './draftStore';
import type { EmailState } from './types';

/*
 * The OAuth return journey of MAIL-FR-03, as a dom
 * test: the Chromium project cannot host it reliably because the dialog reads the page's real
 * `window.location`, which a browser test cannot move without leaving the test page. The host
 * below behaves like the Campaign page's partner panel: the selection and the dialog come from
 * the URL, and a kept draft reopens the dialog (`hasDraft`), exactly as `PartnerDetail` does.
 */

const mocks = vi.hoisted(() => {
  const state: {
    state: EmailState;
    isLoading: boolean;
    connection: { id: string; external_account_id: string; display_name: string } | undefined;
  } = {
    state: 'off',
    isLoading: false,
    connection: {
      id: 'c-1',
      external_account_id: '112233445566778899',
      display_name: 'maya.lind@wrapt.example',
    },
  };
  return {
    redirect: vi.fn<(url: string) => void>(),
    request:
      vi.fn<(method: string, path: string, options?: { body?: unknown }) => Promise<unknown>>(),
    state,
  };
});
vi.mock('./services', () => ({
  useMailServices: () => ({ api: { request: mocks.request } }),
}));
vi.mock('@/shell/integrations/location', () => ({ assignLocation: mocks.redirect }));
vi.mock('./useEmailState', () => ({ useEmailState: () => mocks.state }));

const PARTNERS = [
  { id: 'p-1', name: 'Ines Duarte', email: 'ines@gearlab.example' },
  { id: 'p-2', name: 'Kofi Mensah', email: 'kofi@commitcast.example' },
] as const;
const PATH = '/campaigns/MC-4';

/** Like `partnerReturnTo` of the Campaigns module. */
const returnToOf = (partnerId: string) => `${PATH}?tab=partners&partner=${partnerId}`;

/** The Partners tab: the selected partner comes from the search, like the route's `partner` param. */
function PartnersPage() {
  const selected = new URLSearchParams(window.location.search).get('partner') ?? PARTNERS[0].id;
  const partner = PARTNERS.find((p) => p.id === selected) ?? PARTNERS[0];
  const returnTo = returnToOf(partner.id);
  const [open, setOpen] = useState(() => hasDraft(returnTo));
  return (
    <section aria-label={`Partner ${partner.name}`}>
      <button
        type="button"
        onClick={() => {
          setOpen(true);
        }}
      >
        Send email
      </button>
      <ComposeEmailDialog
        open={open}
        onOpenChange={setOpen}
        to={[{ name: partner.name, email: partner.email }]}
        srcLabel="From a campaign partner"
        returnTo={returnTo}
      />
    </section>
  );
}

/** A page load at `url`: the whole tree is mounted again over the same sessionStorage. */
function load(url: string) {
  cleanup();
  window.history.replaceState(null, '', url);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <PartnersPage />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  sessionStorage.clear();
  takeNotifications();
  mocks.request.mockReset();
  mocks.redirect.mockReset();
  mocks.state.state = 'off';
  mocks.request.mockResolvedValue({
    data: { authorize_url: 'https://accounts.example/consent' },
    response: new Response(null, { status: 202 }),
  });
});
afterEach(() => {
  cleanup();
  window.history.replaceState(null, '', '/');
});

describe('the Google return of the compose dialog on a campaign partner (MAIL-FR-03)', () => {
  it('keeps the text across the redirect, reopens it for the same partner, once', async () => {
    const user = userEvent.setup();
    load(`${PATH}?tab=partners&partner=p-2`);
    expect(screen.getByLabelText('Partner Kofi Mensah')).toBeVisible();

    await user.click(screen.getByRole('button', { name: 'Send email' }));
    const subject = await screen.findByLabelText('Subject');
    await user.type(subject, 'Quick idea');
    await user.type(screen.getByLabelText('Message'), 'Hi Kofi, a short note.');
    await user.click(screen.getByRole('button', { name: 'Reconnect Google to enable email' }));

    // The connection is reconnected for this partner's page, and the browser would now leave.
    await waitFor(() => {
      expect(mocks.redirect).toHaveBeenCalledWith('https://accounts.example/consent');
    });
    const start = mocks.request.mock.calls.find(([, path]) => path.includes(':connect'));
    expect(start?.[2]?.body).toMatchObject({
      features: ['email'],
      return_to: '/campaigns/MC-4?tab=partners&partner=p-2',
    });
    expect(hasDraft(returnToOf('p-2'))).toBe(true);
    expect(hasDraft(returnToOf('p-1'))).toBe(false);

    // The return: the same page with the OAuth params. Email is enabled now.
    mocks.state.state = 'enabled';
    load(`${PATH}?tab=partners&partner=p-2&oauth=connected&email=enabled`);
    expect(screen.getByLabelText('Partner Kofi Mensah')).toBeVisible();
    expect(await screen.findByLabelText('Subject')).toHaveValue('Quick idea');
    expect(screen.getByLabelText('Message')).toHaveValue('Hi Kofi, a short note.');
    expect(screen.queryByRole('button', { name: 'Reconnect Google to enable email' })).toBeNull();
    await waitFor(() => {
      expect(hasDraft(returnToOf('p-2'))).toBe(false);
    });

    // A second reload does not reopen it: the draft was consumed.
    load(`${PATH}?tab=partners&partner=p-2`);
    expect(screen.getByLabelText('Partner Kofi Mensah')).toBeVisible();
    expect(screen.queryByLabelText('Subject')).toBeNull();
  });
});

/** Like the CRM's `SendEmailButton`: no `returnTo`, so the dialog keeps the page's own address. */
function PersonPage() {
  const [open, setOpen] = useState(() =>
    hasDraft(`${window.location.pathname}${window.location.search}`),
  );
  return (
    <section aria-label="Person Ines Duarte">
      <button
        type="button"
        onClick={() => {
          setOpen(true);
        }}
      >
        Send email
      </button>
      <ComposeEmailDialog
        open={open}
        onOpenChange={setOpen}
        to={[{ name: PARTNERS[0].name, email: PARTNERS[0].email }]}
        srcLabel="From a CRM person"
      />
    </section>
  );
}

function loadPerson(url: string) {
  cleanup();
  window.history.replaceState(null, '', url);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <PersonPage />
    </QueryClientProvider>,
  );
}

describe('a failed Google return of the compose dialog on a CRM person (ADR-0015, 2026-12-17)', () => {
  const starts = () =>
    mocks.request.mock.calls
      .filter(([, path]) => path.includes(':connect'))
      .map(([, , options]) => (options?.body as { return_to?: string } | undefined)?.return_to);

  it('reopens the draft, and a second try does not carry the first outcome in return_to', async () => {
    const user = userEvent.setup();
    loadPerson('/crm/people/P-12?tab=timeline');
    await user.click(screen.getByRole('button', { name: 'Send email' }));
    await user.type(await screen.findByLabelText('Subject'), 'Quick idea');
    await user.click(screen.getByRole('button', { name: 'Reconnect Google to enable email' }));
    await waitFor(() => {
      expect(starts()).toEqual(['/crm/people/P-12?tab=timeline']);
    });

    // The consent failed: the callback came back to the same page with its outcome.
    loadPerson('/crm/people/P-12?tab=timeline&oauth=failed&reason=access_denied&provider=google');
    expect(await screen.findByLabelText('Subject')).toHaveValue('Quick idea');
    await user.click(screen.getByRole('button', { name: 'Reconnect Google to enable email' }));
    await waitFor(() => {
      expect(starts()).toEqual(['/crm/people/P-12?tab=timeline', '/crm/people/P-12?tab=timeline']);
    });
    // The kept draft is found again on the clean address the next return lands on.
    expect(hasDraft('/crm/people/P-12?tab=timeline')).toBe(true);
  });
});
