import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { cardFaceResolver } from '../find/card-face';
import { boardItem, fakeUi, makeBoardStore } from '../test-support';

const KEY = ['tasks', 'entity', 'T-205'];
let answer: () => Promise<unknown>;
const queryFn = vi.fn(() => answer());

vi.mock('@/shell/sdk', () => ({
  entityQuery: (ref: string) =>
    ref === 'T-205' ? { queryKey: KEY, queryFn, retry: false } : undefined,
  useEntity: vi.fn(),
}));

const { RefFaces } = await import('./RefFaces');

const card = boardItem({ t: 'ref_card', d: { ref: 'T-205', title: 'Stored title' } });
const face = () => cardFaceResolver(card);

function mount() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const store = makeBoardStore([{ n: 1, t: 'ref_card', x: 0, y: 0, d: { ref: 'T-205' } }]);
  const view = render(
    <QueryClientProvider client={client}>
      <RefFaces ui={fakeUi(store)} />
    </QueryClientProvider>,
  );
  return { client, ...view };
}

afterEach(() => {
  queryFn.mockClear();
});

describe('the card faces in canvas mode', () => {
  it('follows an entity that was readable and is now denied, with no card mounted', async () => {
    answer = () => Promise.resolve({ title: 'Live title' });
    const { client } = mount();
    await waitFor(() => {
      expect(face()).toEqual({ available: true, title: 'Live title' });
    });
    // The realtime bridge invalidates the entity; the refetch is refused.
    answer = () => Promise.reject(new Error('forbidden'));
    await client.invalidateQueries({ queryKey: KEY });
    await waitFor(() => {
      expect(face()).toEqual({ available: false, title: '' });
    });
  });

  it('picks up a rename after an invalidation', async () => {
    answer = () => Promise.resolve({ title: 'Live title' });
    const { client } = mount();
    await waitFor(() => {
      expect(face().title).toBe('Live title');
    });
    answer = () => Promise.resolve({ title: 'Renamed' });
    await client.invalidateQueries({ queryKey: KEY });
    await waitFor(() => {
      expect(face().title).toBe('Renamed');
    });
  });

  it('loads the entity again when the cache drops it (ACL quarantine) and shows it denied', async () => {
    answer = () => Promise.resolve({ title: 'Live title' });
    const { client } = mount();
    await waitFor(() => {
      expect(face().available).toBe(true);
    });
    answer = () => Promise.reject(new Error('forbidden'));
    const before = queryFn.mock.calls.length;
    client.removeQueries({ queryKey: KEY });
    await waitFor(() => {
      expect(queryFn.mock.calls.length).toBeGreaterThan(before);
    });
    await waitFor(() => {
      expect(face()).toEqual({ available: false, title: '' });
    });
  });
});
