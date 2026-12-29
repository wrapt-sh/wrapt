import { QueryClientProvider, type QueryClient } from '@tanstack/react-query';
import { render, waitFor } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { newQueryClient } from '@/test/data-layer';
import { createModuleRegistry } from '../registry';
import { useContact } from './use-contact';

const mocks = vi.hoisted(() => ({ crm: false }));
vi.mock('./use-crm-on', () => ({ useCrmOn: () => mocks.crm }));

/** What was asked, one entry per request. */
let asked: string[][] = [];
const server = setupServer(
  http.get('/api/v1/refs\\:resolve', ({ request }) => {
    const refs = (new URL(request.url).searchParams.get('refs') ?? '').split(',');
    asked.push(refs);
    return HttpResponse.json({
      items: refs.map((ref) =>
        ref === 'C-404'
          ? { ref, canonical_ref: ref, state: 'unavailable', title: null, url: null }
          : ref === 'C-403'
            ? { ref, canonical_ref: ref, state: 'restricted', title: null, url: null }
            : { ref, canonical_ref: ref, state: 'active', title: `Name of ${ref}`, url: '/?peek=' },
      ),
    });
  }),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
let client: QueryClient;
beforeEach(() => {
  asked = [];
  mocks.crm = false;
  client = newQueryClient();
  setDataLayer(
    createDataLayer(client, {
      registry: createModuleRegistry([]),
      viewer: () => ({ role: 'admin', features: [] }),
    }),
  );
});
afterEach(() => {
  server.resetHandlers();
  setDataLayer(undefined);
});

function Contact({ refId }: { refId: string | undefined }) {
  const { opens, name } = useContact(refId);
  return <li>{`${refId ?? 'none'}: ${opens ? 'opens' : 'text'}, ${name ?? 'no name'}`}</li>;
}
const show = (refs: readonly (string | undefined)[]) =>
  render(
    <QueryClientProvider client={client}>
      {refs.map((ref, n) => (
        <Contact key={n} refId={ref} />
      ))}
    </QueryClientProvider>,
  );
const lines = () => [...document.querySelectorAll('li')].map((li) => li.textContent);

describe('useContact', () => {
  it('asks nothing while the CRM is on: every contact opens as before', async () => {
    mocks.crm = true;
    show(['C-4', undefined]);
    await new Promise((r) => setTimeout(r, 20));
    expect(lines()).toEqual(['C-4: opens, no name', 'none: text, no name']);
    expect(asked).toEqual([]);
  });

  it('asks for the contacts of a table in one request while the CRM is off', async () => {
    show(['C-4', 'C-404', 'C-403', 'C-4', 'P-9', undefined]);
    expect(lines()[0]).toBe('C-4: text, no name');
    await waitFor(() => {
      expect(lines()).toEqual([
        'C-4: opens, Name of C-4',
        'C-404: text, no name',
        'C-403: text, no name',
        'C-4: opens, Name of C-4',
        'P-9: opens, Name of P-9',
        'none: text, no name',
      ]);
    });
    expect(asked).toEqual([['C-4', 'C-404', 'C-403', 'P-9']]);
  });

  it('asks for at most 100 at a time', async () => {
    show(Array.from({ length: 130 }, (_, n) => `C-${String(n + 500)}`));
    await waitFor(() => {
      expect(lines().every((line) => line.includes('opens'))).toBe(true);
    });
    expect(asked.map((refs) => refs.length).sort((a, b) => a - b)).toEqual([30, 100]);
  });

  it('leaves the names as text when the read fails', async () => {
    server.use(
      http.get('/api/v1/refs\\:resolve', () =>
        HttpResponse.json({ title: 'x', status: 400, code: 'x' }, { status: 400 }),
      ),
    );
    show(['C-4', 'C-5']);
    await new Promise((r) => setTimeout(r, 50));
    expect(lines()).toEqual(['C-4: text, no name', 'C-5: text, no name']);
  });
});
