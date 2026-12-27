import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { Suspense } from 'react';
import { describe, expect, it } from 'vitest';
import { mockLoops } from '@/mocks/loops';
import { modules } from '@/modules';
import { open, queryClient, server, setupLoopsWorld } from './harness';

setupLoopsWorld();

const NavCount = (() => {
  const count = modules.find((m) => m.id === 'loops')?.navCount;
  if (!count) throw new Error('the Loops manifest has no navCount');
  return count;
})();

const mount = async () => {
  // Sign in and load the data layer the way the app does, then render the tab count alone.
  await open('/loops/L-2');
  await screen.findByRole('heading', { level: 2, name: 'Enrich paying customers' });
  return render(
    <QueryClientProvider client={queryClient}>
      <Suspense fallback={null}>
        <NavCount />
      </Suspense>
    </QueryClientProvider>,
  );
};

describe('the Loops tab count (AG7b F3, D10)', () => {
  it('says how many results wait for review, in the accent style', async () => {
    await mount();
    const count = await screen.findByText('5 to review');
    expect(count.className).toContain('text-accent-ink');
  });

  it('shows the number of loops when nothing waits', async () => {
    for (const loop of mockLoops.loops.values()) for (const run of loop.runs) run.outputs = [];
    await mount();
    const count = await screen.findByText(String(mockLoops.loops.size));
    expect(count.className).not.toContain('text-accent-ink');
    expect(screen.queryByText(/to review/)).toBeNull();
  });

  it('shows nothing while the loops load or when they cannot be read', async () => {
    await open('/loops/L-2');
    await screen.findByRole('heading', { level: 2, name: 'Enrich paying customers' });
    server.use(http.get('/api/v1/loops', () => HttpResponse.json({}, { status: 500 })));
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const { container } = render(
      <QueryClientProvider client={client}>
        <Suspense fallback={null}>
          <NavCount />
        </Suspense>
      </QueryClientProvider>,
    );
    expect(container.textContent).toBe('');
    await waitFor(() => {
      expect(
        client
          .getQueryCache()
          .getAll()
          .some((q) => q.state.status === 'error'),
      ).toBe(true);
    });
    expect(container.textContent).toBe('');
  });
});
