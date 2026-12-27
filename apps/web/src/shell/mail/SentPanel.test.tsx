import { QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { setDataLayer } from '@/data/current';
import { makeLayer } from '@/test/data-layer';
import { runAxe } from '@/test/axe';
import { SentPanel } from './SentPanel';
import type { SendRequest, SendRequestPage } from './types';

const mocks = vi.hoisted(() => ({
  mail: true,
  request:
    vi.fn<
      (
        method: string,
        path: string,
        options?: { query?: Record<string, unknown> },
      ) => Promise<unknown>
    >(),
}));
vi.mock('@/shell/plugins/use-plugin-enabled', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/plugins/use-plugin-enabled')>()),
  usePluginEnabled: (plugin: string) => (plugin === 'mail' ? mocks.mail : true),
}));
vi.mock('@/shell/projects/selectors', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/projects/selectors')>()),
  useCurrentProject: () => ({ slug: 'halcyon' }),
}));
vi.mock('./services', () => ({
  useMailServices: () => ({ api: { request: mocks.request } }),
}));

const send = (n: number, over: Partial<SendRequest> = {}): SendRequest => ({
  id: `send-${String(n)}`,
  status: 'sent',
  to: [`person${String(n)}@kestrel-robotics.example`],
  cc: [],
  subject: `Subject ${String(n)}`,
  source_ref: { kind: 'crm_company', ref: 'C-1' },
  subject_refs: ['C-1'],
  sender: { name: 'Maya Lind', address: 'maya@wrapt.example' },
  created_at: '2026-10-20T10:00:00Z',
  sent_at: '2026-10-20T10:00:01Z',
  ...over,
});
const page = (items: SendRequest[], next?: string) => ({
  data: { items, next_cursor: next ?? null } satisfies SendRequestPage,
  response: new Response(null, { status: 200 }),
});

function renderPanel(
  props: Parameters<typeof SentPanel>[0] = { sourceKind: 'crm_company', sourceRef: 'C-1' },
) {
  const { queryClient } = makeLayer();
  return render(
    <QueryClientProvider client={queryClient}>
      <SentPanel {...props} />
    </QueryClientProvider>,
  );
}

beforeEach(() => {
  mocks.request.mockReset();
  mocks.mail = true;
});
afterEach(() => {
  setDataLayer(undefined);
});

describe('SentPanel', () => {
  it('lists the sends with subject, recipients, status and no body', async () => {
    mocks.request.mockResolvedValue(
      page([
        send(1, { cc: ['sam@driftwood.example'] }),
        send(2, { status: 'sending' }),
        send(3, { status: 'failed', error_code: 'provider_rejected' }),
      ]),
    );
    renderPanel();
    const section = await screen.findByRole('region', { name: 'Sent by you' });
    const rows = within(section).getAllByRole('listitem');
    expect(rows).toHaveLength(3);
    expect(rows[0]).toHaveTextContent('Subject 1');
    expect(rows[0]).toHaveTextContent(
      'to person1@kestrel-robotics.example, cc sam@driftwood.example',
    );
    expect(within(rows[0] as HTMLElement).getByText('Sent')).toBeVisible();
    expect(within(rows[1] as HTMLElement).getByText('Sending')).toBeVisible();
    expect(within(rows[2] as HTMLElement).getByText('Failed')).toBeVisible();
    expect(within(section).queryByRole('button', { name: 'Load more' })).toBeNull();
    const [method, path, options] = mocks.request.mock.calls[0] ?? [];
    expect(method).toBe('GET');
    expect(path).toBe('/api/v1/outreach/messages');
    expect(options?.query).toMatchObject({ source_kind: 'crm_company', source_ref: 'C-1' });
  });

  it('names the current project, so a person in several projects is not refused', async () => {
    mocks.request.mockResolvedValue(page([send(1)]));
    renderPanel();
    await screen.findByText('Subject 1');
    expect(mocks.request.mock.calls[0]?.[2]?.query).toMatchObject({ project: 'halcyon' });
  });

  it('loads a second page with Load more, by next_cursor', async () => {
    const user = userEvent.setup();
    mocks.request
      .mockResolvedValueOnce(page([send(1), send(2)], 'cursor-2'))
      .mockResolvedValueOnce(page([send(3)]));
    renderPanel();
    await screen.findByText('Subject 1');
    await user.click(screen.getByRole('button', { name: 'Load more' }));
    expect(await screen.findByText('Subject 3')).toBeVisible();
    expect(screen.getAllByRole('listitem')).toHaveLength(3);
    expect(mocks.request.mock.calls[1]?.[2]?.query).toMatchObject({ cursor: 'cursor-2' });
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'Load more' })).toBeNull();
    });
  });

  it('renders nothing when there are no sends', async () => {
    mocks.request.mockResolvedValue(page([]));
    const { container } = renderPanel();
    await waitFor(() => {
      expect(mocks.request).toHaveBeenCalled();
    });
    expect(container).toBeEmptyDOMElement();
  });

  it('makes no request and renders nothing while Mail is not enabled (PL7)', async () => {
    mocks.mail = false;
    mocks.request.mockResolvedValue(page([send(1)]));
    const { container } = renderPanel();
    await Promise.resolve();
    expect(mocks.request).not.toHaveBeenCalled();
    expect(container).toBeEmptyDOMElement();
  });

  it('has no axe violations', async () => {
    mocks.request.mockResolvedValue(page([send(1)], 'c'));
    const { container } = renderPanel();
    await screen.findByText('Subject 1');
    expect(await runAxe(container)).toEqual([]);
  });
});
