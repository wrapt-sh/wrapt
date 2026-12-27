import {
  QueryClient,
  QueryClientProvider,
  useQuery,
  type InvalidateQueryFilters,
} from '@tanstack/react-query';
import { entityKey, auxKey, unwrap, type FetchResultLike } from '@wrapt/api-client/query';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { DirectoryMerges } from './DirectoryMerges';

const state = vi.hoisted(() => ({
  notify: vi.fn<(arg: { title: string }) => void>(),
  role: 'admin',
  client: undefined as undefined | import('@tanstack/react-query').QueryClient,
}));

// The SDK as a module sees it: the user comes from the test, names are plain text, and the
// read epochs are the test client's own invalidation. Transport is real, over MSW.
vi.mock('@/shell/sdk', async (importOriginal) => {
  const sdk = await importOriginal<typeof import('@/shell/sdk')>();
  return {
    ...sdk,
    notify: (arg: { title: string }) => {
      state.notify(arg);
    },
    useCurrentUser: () => ({ id: 'u1', name: 'Test', handle: 'test', role: state.role }),
    PersonName: ({ userId }: { userId: string }) => <span>{`Person ${userId}`}</span>,
    auxQueryOptions: <T,>(args: {
      module: 'crm';
      name: string;
      params?: unknown;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => ({
      queryKey: auxKey(args.module, args.name, args.params),
      queryFn: async ({ signal }: { signal: AbortSignal }) => unwrap(await args.fetch(signal)),
    }),
    currentProjectSlug: () => undefined,
    invalidateQueries: (filters: InvalidateQueryFilters) =>
      state.client?.invalidateQueries(filters),
  };
});

const future = new Date(Date.now() + 80 * 86_400_000).toISOString();
const past = new Date(Date.now() - 86_400_000).toISOString();
const merge = (over: Record<string, unknown> = {}) => ({
  merge_id: '0198a000-0000-7000-8000-000000000c31',
  from: { ref: 'C-31', name: 'Kestrel Robotics GmbH' },
  at: '2026-11-28T10:00:00Z',
  by: 'u-nadia',
  undo_until: future,
  nothing_to_restore: [],
  ...over,
});
let merges: unknown[] = [];
let peekStatus = 200;
let peeks = 0;
let undoResponse: () => Response = () =>
  HttpResponse.json({
    from_ref: 'C-31',
    into_ref: 'C-12',
    merge_id: 'x',
    kept: [],
    restored: {},
  });
const posted: unknown[] = [];
const keys: (string | null)[] = [];

const server = setupServer(
  http.get('/api/v1/directory/:ref', () => {
    peeks += 1;
    return peekStatus === 200
      ? HttpResponse.json({ ref: 'C-12', merges })
      : HttpResponse.json({ title: 'x', status: peekStatus }, { status: peekStatus });
  }),
  http.post('/api/v1/directory/:ref\\:unmerge', async ({ request }) => {
    posted.push(await request.json());
    keys.push(request.headers.get('Idempotency-Key'));
    return undoResponse();
  }),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  state.role = 'admin';
  merges = [merge()];
  peekStatus = 200;
  peeks = 0;
  posted.length = 0;
  keys.length = 0;
  state.notify.mockClear();
  undoResponse = () =>
    HttpResponse.json({
      from_ref: 'C-31',
      into_ref: 'C-12',
      merge_id: 'x',
      kept: [],
      restored: {},
    });
});
afterEach(() => {
  server.resetHandlers();
});

/** A stand-in for the company read: counts its fetches, so a refetch is visible. */
let companyReads = 0;
function CompanyRead() {
  useQuery({
    queryKey: entityKey('crm', 'C-12'),
    queryFn: () => {
      companyReads += 1;
      return Promise.resolve({});
    },
  });
  return null;
}

function mount(kind: 'company' | 'person' = 'company') {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  state.client = client;
  companyReads = 0;
  return render(
    <QueryClientProvider client={client}>
      <CompanyRead />
      <DirectoryMerges refId="C-12" kind={kind} />
    </QueryClientProvider>,
  );
}

describe('the Merges section', () => {
  it('shows an admin the merge with its date, who merged and the undo window', async () => {
    mount();
    const section = await screen.findByRole('region', { name: 'Merges' });
    expect(section).toHaveTextContent(
      'C-31 Kestrel Robotics GmbH was merged into this company on 28 Nov 2026 by Person u-nadia',
    );
    expect(section).toHaveTextContent('Undo possible until');
    expect(within(section).getByRole('button', { name: 'Undo merge' })).toBeVisible();
  });

  it('says "person" on a person', async () => {
    mount('person');
    expect(await screen.findByText(/was merged into this person on/)).toBeVisible();
  });

  it('draws nothing for a member, and does not even read the peek', async () => {
    state.role = 'member';
    const { container } = mount();
    await new Promise((r) => setTimeout(r, 30));
    expect(container).toBeEmptyDOMElement();
    expect(peeks).toBe(0);
  });

  it('draws nothing when the window is closed, missing or there is no merge', async () => {
    merges = [merge({ undo_until: past }), merge({ merge_id: 'b', undo_until: null })];
    const { container, unmount } = mount();
    await waitFor(() => {
      expect(peeks).toBe(1);
    });
    await new Promise((r) => setTimeout(r, 30));
    expect(container).toBeEmptyDOMElement();
    unmount();
    merges = [];
    const again = mount();
    await waitFor(() => {
      expect(peeks).toBe(2);
    });
    expect(again.container).toBeEmptyDOMElement();
  });

  it('draws nothing when the peek cannot be read', async () => {
    peekStatus = 404;
    const { container } = mount();
    await waitFor(() => {
      expect(peeks).toBe(1);
    });
    await new Promise((r) => setTimeout(r, 30));
    expect(container).toBeEmptyDOMElement();
  });
});

describe('the undo dialog', () => {
  async function open(user: ReturnType<typeof userEvent.setup>) {
    mount();
    await user.click(await screen.findByRole('button', { name: 'Undo merge' }));
    return within(await screen.findByRole('dialog', { name: 'Undo this merge?' }));
  }

  it('says what comes back and what stays', async () => {
    const dialog = await open(userEvent.setup());
    expect(
      dialog.getByText(
        /comes back with the facts it had before the merge\. Plugins move their own/,
      ),
    ).toBeVisible();
    expect(
      dialog.getByText(/Changes made to the merged company since then stay with it\./),
    ).toBeVisible();
    expect(dialog.queryByText(/purged since the merge/)).toBeNull();
  });

  it('names the plugins purged since the merge', async () => {
    merges = [
      merge({
        nothing_to_restore: [
          { plugin: 'meetings', name: 'Meetings' },
          { plugin: 'web-analytics', name: 'Web Analytics' },
        ],
      }),
    ];
    const dialog = await open(userEvent.setup());
    expect(
      dialog.getByText(
        'Meetings, Web Analytics were purged since the merge, so there is nothing to restore there.',
      ),
    ).toBeVisible();
  });

  it('uses "was" for one purged plugin', async () => {
    merges = [merge({ nothing_to_restore: [{ plugin: 'meetings', name: 'Meetings' }] })];
    const dialog = await open(userEvent.setup());
    expect(dialog.getByText(/^Meetings was purged since the merge/)).toBeVisible();
  });

  it('Cancel posts nothing', async () => {
    const user = userEvent.setup();
    const dialog = await open(user);
    await user.click(dialog.getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(posted).toEqual([]);
  });

  it('posts the merge id, reads the records again, closes and says so', async () => {
    const user = userEvent.setup();
    const dialog = await open(user);
    const reads = companyReads;
    const peeksBefore = peeks;
    await user.click(dialog.getByRole('button', { name: 'Undo merge' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(posted).toEqual([{ merge_id: '0198a000-0000-7000-8000-000000000c31' }]);
    await waitFor(() => {
      expect(companyReads).toBeGreaterThan(reads);
      expect(peeks).toBeGreaterThan(peeksBefore);
    });
    expect(state.notify.mock.calls.map(([n]) => n.title)).toEqual([
      'Merge undone. C-31 is back with the facts it had.',
    ]);
  });

  it('mentions the rows that stayed', async () => {
    undoResponse = () =>
      HttpResponse.json({
        from_ref: 'C-31',
        into_ref: 'C-12',
        merge_id: 'x',
        kept: [
          { table: 'field', reason: 'changed_after_merge', field: 'name' },
          { table: 'relation', reason: 'deleted_after_merge', id: 'r1' },
        ],
        restored: {},
      });
    const user = userEvent.setup();
    const dialog = await open(user);
    await user.click(dialog.getByRole('button', { name: 'Undo merge' }));
    await waitFor(() => {
      expect(state.notify.mock.calls.map(([n]) => n.title)).toEqual([
        'Merge undone. C-31 is back with the facts it had. 2 rows stayed as they are now.',
      ]);
    });
  });

  it.each([
    ['already_undone', /already undone/],
    ['unmerge_unavailable', /can no longer be undone/],
    ['unmerge_window_closed', /90 days/],
    ['unmerge_conflict', /clashes/],
    ['project_archived', /archived/],
  ])('keeps the dialog open and says why on %s', async (reason, text) => {
    undoResponse = () =>
      HttpResponse.json(
        { type: 'about:blank', title: 'Conflict', status: 409, code: 'conflict', reason },
        { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
      );
    const user = userEvent.setup();
    const dialog = await open(user);
    await user.click(dialog.getByRole('button', { name: 'Undo merge' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(text);
    expect(screen.getByRole('dialog', { name: 'Undo this merge?' })).toBeVisible();
    expect(state.notify).not.toHaveBeenCalled();
  });
});

describe('the undo dialog stays and matches the mockup', () => {
  async function open(user: ReturnType<typeof userEvent.setup>) {
    mount();
    await user.click(await screen.findByRole('button', { name: 'Undo merge' }));
    return within(await screen.findByRole('dialog', { name: 'Undo this merge?' }));
  }
  const conflict = (reason: string) =>
    HttpResponse.json(
      { type: 'about:blank', title: 'Conflict', status: 409, code: 'conflict', reason },
      { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
    );

  it('keeps the open dialog and its sentence when the refreshed peek has no merge left', async () => {
    undoResponse = () => {
      merges = [];
      return conflict('already_undone');
    };
    const user = userEvent.setup();
    const dialog = await open(user);
    await user.click(dialog.getByRole('button', { name: 'Undo merge' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(/already undone/);
    await waitFor(() => {
      expect(peeks).toBeGreaterThan(1);
    });
    await new Promise((r) => setTimeout(r, 30));
    expect(screen.getByRole('dialog', { name: 'Undo this merge?' })).toBeVisible();
    expect(screen.getByRole('alert')).toHaveTextContent(/already undone/);
  });

  it('sends one Idempotency-Key across a retry', async () => {
    let first = true;
    undoResponse = () => {
      if (first) {
        first = false;
        return HttpResponse.json(
          { type: 'about:blank', title: 'Unavailable', status: 503, code: 'unavailable' },
          { status: 503, headers: { 'Content-Type': 'application/problem+json' } },
        );
      }
      return HttpResponse.json({
        from_ref: 'C-31',
        into_ref: 'C-12',
        merge_id: 'x',
        kept: [],
        restored: {},
      });
    };
    const user = userEvent.setup();
    const dialog = await open(user);
    await user.click(dialog.getByRole('button', { name: 'Undo merge' }));
    await dialog.findByRole('alert');
    await user.click(dialog.getByRole('button', { name: 'Undo merge' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(keys).toHaveLength(2);
    expect(keys[0]).toBeTruthy();
    expect(keys[1]).toBe(keys[0]);
  });

  it('puts the explanation in a shaded note, not in the header', async () => {
    merges = [merge({ nothing_to_restore: [{ plugin: 'meetings', name: 'Meetings' }] })];
    const dialog = await open(userEvent.setup());
    const notes = dialog.getAllByRole('note');
    expect(notes).toHaveLength(2);
    expect(notes[0]).toHaveTextContent(/C-31 comes back with the facts it had/);
    expect(notes[1]).toHaveTextContent(/Meetings was purged since the merge/);
    expect(notes[0]?.querySelector('svg')).not.toBeNull();
    expect(notes[1]?.querySelector('svg')).not.toBeNull();
  });
});
