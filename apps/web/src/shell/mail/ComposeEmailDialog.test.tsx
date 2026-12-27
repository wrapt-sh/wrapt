import { ApiError } from '@wrapt/api-client/query';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { takeNotifications } from '@/data/notify';
import { runAxe } from '@/test/axe';
import { ComposeEmailDialog, type ComposeEmailDialogProps } from './ComposeEmailDialog';
import { peekDraft, saveDraft } from './draftStore';
import type { EmailState, SendMessageBody, SendRequest } from './types';

interface MockState {
  state: EmailState;
  isLoading: boolean;
  connection: { id: string; external_account_id: string; display_name: string } | undefined;
}

const mocks = vi.hoisted(() => {
  const state: MockState = { state: 'enabled', isLoading: false, connection: undefined };
  return {
    redirect: vi.fn<(url: string) => void>(),
    request:
      vi.fn<
        (
          method: string,
          path: string,
          options?: { body?: unknown; idempotencyKey?: string },
        ) => Promise<unknown>
      >(),
    state,
  };
});
vi.mock('./services', () => ({
  useMailServices: () => ({ api: { request: mocks.request } }),
}));
vi.mock('@/shell/integrations/location', () => ({ assignLocation: mocks.redirect }));
vi.mock('./useEmailState', () => ({ useEmailState: () => mocks.state }));

const ME = 'maya.lind@wrapt.example';
const JONAS = { name: 'Jonas Weber', email: 'jonas@kestrel-robotics.example' };

const sent = (over: Partial<SendRequest> = {}): SendRequest => ({
  id: 'send-1',
  status: 'sent',
  to: [JONAS.email],
  cc: [],
  subject: 'Next steps',
  subject_refs: [],
  sender: { name: 'Maya Lind', address: ME },
  created_at: '2026-11-03T10:00:00Z',
  ...over,
});

function setState(state: EmailState) {
  mocks.state = {
    state,
    isLoading: false,
    connection:
      state === 'none'
        ? undefined
        : { id: 'c-1', external_account_id: '112233445566778899', display_name: ME },
  };
}

const posts = () =>
  mocks.request.mock.calls
    .filter(([method]) => method === 'POST')
    .map(([, , options]) => options?.body as SendMessageBody);

const keys = () =>
  mocks.request.mock.calls
    .filter(([method]) => method === 'POST')
    .map(([, , options]) => options?.idempotencyKey);

function open(props: Partial<ComposeEmailDialogProps> = {}) {
  const onOpenChange = vi.fn<(open: boolean) => void>();
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  });
  const view = render(
    <QueryClientProvider client={client}>
      <ComposeEmailDialog
        open
        onOpenChange={onOpenChange}
        to={[JONAS]}
        srcLabel="From Kestrel Robotics, CRM company"
        ctx="Kestrel Robotics"
        subject="Next steps"
        body={'Hi Jonas,\n\n**Two things**.'}
        returnTo="/crm/companies/C-1"
        {...props}
      />
    </QueryClientProvider>,
  );
  return { onOpenChange, ...view };
}

beforeEach(() => {
  sessionStorage.clear();
  takeNotifications();
  mocks.request.mockReset();
  mocks.redirect.mockReset();
  mocks.request.mockResolvedValue({ data: sent(), response: new Response(null, { status: 201 }) });
  setState('enabled');
});
afterEach(() => {
  vi.restoreAllMocks();
});

describe('ComposeEmailDialog', () => {
  it('opens with the prefill: From read-only, To chip, context tag, source label', () => {
    open();
    const dialog = screen.getByRole('dialog', { name: 'New email' });
    expect(within(dialog).getByText(ME)).toBeVisible();
    expect(within(dialog).getByText('Sends from your Gmail')).toBeVisible();
    expect(within(dialog).getByText('Jonas Weber')).toBeVisible();
    expect(within(dialog).getByText(JONAS.email)).toBeVisible();
    expect(
      within(dialog).getByText('Kestrel Robotics', { selector: '[data-slot=mail-context]' }),
    ).toBeVisible();
    expect(within(dialog).getByText('From Kestrel Robotics, CRM company')).toBeVisible();
    expect(within(dialog).getByLabelText('Subject')).toHaveValue('Next steps');
    expect(within(dialog).getByLabelText('Subject')).toHaveAttribute('maxlength', '200');
    expect(
      within(dialog).getByText('Plain text and simple formatting. No tracking.'),
    ).toBeVisible();
  });

  it('adds a chip on Enter or comma, removes it, and names an invalid address', async () => {
    const user = userEvent.setup();
    open({ to: [] });
    const to = screen.getByLabelText('To');
    await user.type(to, 'tom.becker@wrapt.example{Enter}');
    expect(screen.getByText('tom.becker')).toBeVisible();
    await user.type(to, 'lea@tessellate.example,');
    expect(screen.getByText('lea')).toBeVisible();
    await user.type(to, 'nope{Enter}');
    expect(screen.getByRole('alert')).toHaveTextContent('nope is not a valid email address.');
    await user.clear(to);
    await user.click(screen.getByRole('button', { name: 'Remove tom.becker' }));
    expect(screen.queryByText('tom.becker')).toBeNull();
  });

  it('keeps Send disabled until there is a recipient and a subject', async () => {
    const user = userEvent.setup();
    open({ to: [], subject: '' });
    const send = screen.getByRole('button', { name: /^Send/ });
    expect(send).toBeDisabled();
    await user.type(screen.getByLabelText('To'), 'jonas@kestrel-robotics.example{Enter}');
    expect(send).toBeDisabled();
    await user.type(screen.getByLabelText('Subject'), 'Hello');
    expect(send).toBeEnabled();
    await user.type(screen.getByLabelText(/^Cc/), 'bad address');
    expect(screen.getByRole('alert')).toHaveTextContent('Cc: bad is not a valid email address.');
    expect(send).toBeDisabled();
  });

  it('switches between Write and Preview and escapes raw HTML', async () => {
    const user = userEvent.setup();
    const { container } = open({ body: 'Hello **there** <img src=x onerror=alert(1)>' });
    await user.click(screen.getByRole('button', { name: 'Preview' }));
    expect((await screen.findByText('there')).tagName).toBe('STRONG');
    expect(container.ownerDocument.querySelector('img')).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Write' }));
    expect(screen.getByLabelText('Message')).toHaveValue(
      'Hello **there** <img src=x onerror=alert(1)>',
    );
  });

  it('sends once on a double click, with the same idempotency key, then toasts and closes', async () => {
    const user = userEvent.setup();
    const onSent = vi.fn();
    const onViewTimeline = vi.fn();
    const { onOpenChange } = open({
      onSent,
      onViewTimeline,
      sourceRef: { kind: 'campaign_partner', ref: 'MC-1' },
      subjectRefs: ['C-1'],
      to: [JONAS],
    });
    await user.type(screen.getByLabelText(/^Cc/), 'sam@driftwood.example');
    await user.dblClick(screen.getByRole('button', { name: /^Send/ }));
    await waitFor(() => {
      expect(onOpenChange).toHaveBeenCalledWith(false);
    });
    const bodies = posts();
    expect(bodies).toHaveLength(1);
    expect(bodies[0]).toMatchObject({
      to: [JONAS.email],
      cc: ['sam@driftwood.example'],
      subject: 'Next steps',
      body_md: 'Hi Jonas,\n\n**Two things**.',
      source_ref: { kind: 'campaign_partner', ref: 'MC-1' },
      subject_refs: ['C-1'],
    });
    expect(typeof keys()[0]).toBe('string');
    expect(bodies[0]).not.toHaveProperty('idempotency_key');
    expect(onSent).toHaveBeenCalledWith(expect.objectContaining({ id: 'send-1' }));
    const toast = takeNotifications().find((n) => n.title === 'Sent.');
    expect(toast?.action?.label).toBe('View on timeline');
    toast?.action?.onClick();
    expect(onViewTimeline).toHaveBeenCalledOnce();
  });

  it('sends on Ctrl+Enter from the message box, once', async () => {
    const user = userEvent.setup();
    const { onOpenChange } = open();
    await user.click(screen.getByLabelText('Message'));
    await user.keyboard('{Control>}{Enter}{/Control}');
    await waitFor(() => {
      expect(onOpenChange).toHaveBeenCalledWith(false);
    });
    expect(posts()).toHaveLength(1);
  });

  it('shows a failed send inline and sends a new attempt under a new key', async () => {
    const user = userEvent.setup();
    mocks.request.mockResolvedValueOnce({
      data: sent({ status: 'failed', error_code: 'provider_rejected' }),
      response: new Response(null, { status: 201 }),
    });
    const { onOpenChange } = open();
    await user.click(screen.getByRole('button', { name: /^Send/ }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'The email was not sent. Nothing left Gmail. You can try again.',
    );
    expect(onOpenChange).not.toHaveBeenCalled();
    await user.click(screen.getByRole('button', { name: /^Send/ }));
    await waitFor(() => {
      expect(posts()).toHaveLength(2);
    });
    expect(keys()[1]).not.toBe(keys()[0]);
  });

  it('says to check the Sent folder after an unknown outcome and keeps the key', async () => {
    const user = userEvent.setup();
    mocks.request.mockResolvedValue({
      data: sent({ status: 'failed', error_code: 'unknown_outcome' }),
      response: new Response(null, { status: 201 }),
    });
    open();
    await user.click(screen.getByRole('button', { name: /^Send/ }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Check your Sent folder before sending again.',
    );
    await user.click(screen.getByRole('button', { name: /^Send/ }));
    await waitFor(() => {
      expect(posts()).toHaveLength(2);
    });
    expect(keys()[1]).toBe(keys()[0]);
  });

  it.each([
    ['a network error', new ApiError({ kind: 'network', status: 0 })],
    ['a 503', new ApiError({ kind: 'server', status: 503 })],
    [
      'a 409 in_flight',
      new ApiError({
        kind: 'conflict',
        status: 409,
        code: 'conflict',
        problem: {
          type: 'https://wrapt.example/problems/conflict',
          title: 'In flight',
          status: 409,
          code: 'conflict',
          reason: 'in_flight',
        },
      }),
    ],
    [
      'the 409 replay refusal of a completed key',
      new ApiError({
        kind: 'conflict',
        status: 409,
        code: 'conflict',
        problem: {
          type: 'https://wrapt.example/problems/conflict',
          title: 'Conflict',
          status: 409,
          code: 'conflict',
          completed_status: 201,
        },
      }),
    ],
  ])(
    'says %s may have sent it, never retries by itself, and retries under the same key',
    async (_name, failure) => {
      const user = userEvent.setup();
      mocks.request.mockRejectedValue(failure);
      open();
      await user.click(screen.getByRole('button', { name: /^Send/ }));
      expect(await screen.findByRole('alert')).toHaveTextContent(
        'The email may have been sent. Check your Gmail Sent folder before sending again.',
      );
      await act(async () => {
        await new Promise((resolve) => setTimeout(resolve, 50));
      });
      expect(posts()).toHaveLength(1);
      await user.click(screen.getByRole('button', { name: /^Send/ }));
      await waitFor(() => {
        expect(posts()).toHaveLength(2);
      });
      expect(keys()[1]).toBe(keys()[0]);
    },
  );

  it('says it was not sent, and mints a new key, when the server refuses a reused key with a 422', async () => {
    const user = userEvent.setup();
    mocks.request.mockRejectedValue(
      new ApiError({
        kind: 'validation',
        status: 422,
        code: 'idempotency_key_reused',
        message: 'The Idempotency-Key was used for another message',
        problem: {
          type: 'https://wrapt.example/problems/idempotency_key_reused',
          title: 'The Idempotency-Key was used for another message',
          status: 422,
          code: 'idempotency_key_reused',
          reason: 'idempotency_key_reused',
        },
      }),
    );
    open();
    await user.click(screen.getByRole('button', { name: /^Send/ }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'The email was not sent. Check your connection and try again.',
    );
    await user.click(screen.getByRole('button', { name: /^Send/ }));
    await waitFor(() => {
      expect(posts()).toHaveLength(2);
    });
    expect(keys()[1]).not.toBe(keys()[0]);
  });

  it("shows the connection address in From, never Google's account id", () => {
    open();
    const from = screen.getByRole('group', { name: 'From' });
    expect(from).toHaveTextContent(ME);
    expect(from).not.toHaveTextContent('112233445566778899');
  });

  it.each(['mail_not_enabled', 'reconnect_needed'])(
    'switches to the reconnect variant when the server answers %s',
    async (reason) => {
      const user = userEvent.setup();
      mocks.request.mockRejectedValue(
        new ApiError({
          kind: 'conflict',
          status: 409,
          code: 'conflict',
          problem: {
            type: 'https://wrapt.example/problems/conflict',
            title: 'Email is not enabled',
            status: 409,
            code: 'conflict',
            reason,
          },
        }),
      );
      open();
      await user.click(screen.getByRole('button', { name: /^Send/ }));
      expect(
        await screen.findByRole('button', { name: 'Reconnect Google to enable email' }),
      ).toBeVisible();
      expect(screen.queryByRole('button', { name: /^Send/ })).toBeNull();
      expect(screen.getByLabelText('Message')).toHaveValue('Hi Jonas,\n\n**Two things**.');
      expect(screen.getByText('Email is not enabled yet')).toBeVisible();
    },
  );

  it.each([
    ['off', 'Email is not enabled yet'],
    ['none', 'Email is not enabled yet'],
    ['reauth', 'Google needs to be reconnected'],
  ] as const)('replaces Send with the reconnect button when email is %s', (state, hint) => {
    setState(state);
    open();
    expect(screen.getByText(hint)).toBeVisible();
    expect(screen.queryByRole('button', { name: /^Send/ })).toBeNull();
    expect(screen.getByRole('button', { name: 'Reconnect Google to enable email' })).toBeVisible();
    expect(screen.getByText(/Your text is kept\./)).toBeVisible();
  });

  it('saves the text before the Google redirect and restores it once on the next open', async () => {
    const user = userEvent.setup();
    setState('off');
    const redirectStart = {
      data: { authorize_url: 'https://accounts.example/consent' },
      response: new Response(null, { status: 202 }),
    };
    mocks.request.mockResolvedValue(redirectStart);
    const first = open({ body: 'My unsent text', subject: 'Keep me' });
    await user.click(screen.getByRole('button', { name: 'Reconnect Google to enable email' }));
    await waitFor(() => {
      expect(peekDraft('/crm/companies/C-1')?.body).toBe('My unsent text');
    });
    const start = mocks.request.mock.calls.find(([, path]) => path.includes(':connect'));
    expect(start?.[2]?.body).toMatchObject({
      features: ['email'],
      return_to: '/crm/companies/C-1',
    });
    expect(mocks.redirect).toHaveBeenCalledWith('https://accounts.example/consent');
    first.unmount();

    setState('enabled');
    open({ body: '', subject: '' });
    expect(screen.getByLabelText('Message')).toHaveValue('My unsent text');
    expect(screen.getByLabelText('Subject')).toHaveValue('Keep me');
    await waitFor(() => {
      expect(peekDraft('/crm/companies/C-1')).toBeUndefined();
    });
  });

  it('restores a stored draft for the same context only', () => {
    saveDraft('/crm/companies/C-2', { to: [JONAS], cc: '', subject: 'Other', body: 'Other text' });
    open({ body: 'Prefill' });
    expect(screen.getByLabelText('Message')).toHaveValue('Prefill');
  });

  it('asks before discarding text: Keep editing returns, Discard closes', async () => {
    const user = userEvent.setup();
    const { onOpenChange } = open();
    await user.keyboard('{Escape}');
    expect(await screen.findByText('Discard this draft?')).toBeVisible();
    expect(onOpenChange).not.toHaveBeenCalled();
    await user.click(screen.getByRole('button', { name: 'Keep editing' }));
    expect(screen.queryByText('Discard this draft?')).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.getByText('Discard this draft?')).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Discard' }));
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('stays open while a send is in flight, then reports the outcome', async () => {
    const user = userEvent.setup();
    const onSent = vi.fn();
    let finish: (value: unknown) => void = () => undefined;
    mocks.request.mockImplementation(
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    );
    const { onOpenChange } = open({ onSent });
    await user.click(screen.getByRole('button', { name: /^Send/ }));
    await waitFor(() => {
      expect(posts()).toHaveLength(1);
    });
    await user.keyboard('{Escape}');
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(screen.queryByText('Discard this draft?')).toBeNull();
    await act(async () => {
      finish({ data: sent(), response: new Response(null, { status: 201 }) });
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(onSent).toHaveBeenCalledWith(expect.objectContaining({ id: 'send-1' }));
    });
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('closes at once when there is nothing to lose', async () => {
    const user = userEvent.setup();
    const { onOpenChange } = open({ to: [], subject: '', body: '' });
    await user.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(screen.queryByText('Discard this draft?')).toBeNull();
  });

  it('has no axe violations in the compose and discard states', async () => {
    const user = userEvent.setup();
    open();
    expect(await runAxe(document.body)).toEqual([]);
    await user.keyboard('{Escape}');
    await screen.findByText('Discard this draft?');
    expect(await runAxe(document.body)).toEqual([]);
  });
});
