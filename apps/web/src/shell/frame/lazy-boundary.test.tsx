import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { Suspense, type ReactNode } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createVersionStore } from '@/shell/system/version-store';
import { createRetryableLazy, LazyBoundary } from './LazyBoundary';

afterEach(() => {
  vi.restoreAllMocks();
});

describe('LazyBoundary', () => {
  it('shows a compact alert when the import fails, and Reload loads a fresh component', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    let attempts = 0;
    const Part = createRetryableLazy((): Promise<{ default: () => ReactNode }> => {
      attempts += 1;
      return attempts === 1
        ? Promise.reject(new Error('chunk 404'))
        : Promise.resolve({ default: () => <p>The part</p> });
    });
    render(
      <LazyBoundary onReload={Part.reset}>
        <Suspense fallback={null}>
          <Part />
        </Suspense>
      </LazyBoundary>,
    );
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('Could not load this part');
    await userEvent.click(screen.getByRole('button', { name: 'Reload' }));
    expect(await screen.findByText('The part')).toBeVisible();
    await waitFor(() => {
      expect(screen.queryByRole('alert')).toBeNull();
    });
    expect(attempts).toBe(2);
  });

  it('without a reset the same failure comes back (React.lazy caches it)', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const Part = createRetryableLazy((): Promise<{ default: () => ReactNode }> =>
      Promise.reject(new Error('chunk 404')),
    );
    render(
      <LazyBoundary>
        <Suspense fallback={null}>
          <Part />
        </Suspense>
      </LazyBoundary>,
    );
    await userEvent.click(await screen.findByRole('button', { name: 'Reload' }));
    expect(await screen.findByRole('alert')).toBeVisible();
  });

  // Regression (B16): `reset()` built `lazy(loader)` again; a loader that returns one cached
  // promise (the palette's `loadPalette`) gave the new lazy a promise React had already settled,
  // and React 19 looped forever. A synchronous loop cannot be raced against a timer, so a
  // regression here shows as a hung worker; the 5 s test timeout and the runner's own kill
  // limit the damage, and CI treats a hang as a failure.
  it('reset() over a loader that returns one cached promise renders again after unmount', async () => {
    function Hello() {
      return <p>hello</p>;
    }
    const cached = Promise.resolve({ default: Hello });
    const Part = createRetryableLazy<object>(() => cached);
    const view = render(
      <Suspense fallback={<p>wait</p>}>
        <Part />
      </Suspense>,
    );
    expect(await screen.findByText('hello')).toBeVisible();
    view.unmount();
    Part.reset();
    await act(async () => {
      render(
        <Suspense fallback={<p>wait</p>}>
          <Part />
        </Suspense>,
      );
      await Promise.resolve();
    });
    expect(await screen.findByText('hello')).toBeVisible();
  }, 5000);

  it('reports a chunk-load failure to the version store, and only that', async () => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    const store = createVersionStore('dev');
    const Missing = createRetryableLazy((): Promise<{ default: () => ReactNode }> =>
      Promise.reject(new TypeError('Failed to fetch dynamically imported module: /a.js')),
    );
    const Broken = createRetryableLazy((): Promise<{ default: () => ReactNode }> =>
      Promise.reject(new Error('boom')),
    );
    const other = createVersionStore('dev');
    render(
      <>
        <LazyBoundary versionStore={store}>
          <Suspense fallback={null}>
            <Missing />
          </Suspense>
        </LazyBoundary>
        <LazyBoundary versionStore={other}>
          <Suspense fallback={null}>
            <Broken />
          </Suspense>
        </LazyBoundary>
      </>,
    );
    await waitFor(() => {
      expect(screen.getAllByRole('alert')).toHaveLength(2);
    });
    expect(store.getState().state).toBe('available');
    expect(other.getState().state).toBe('current');
  });
});
