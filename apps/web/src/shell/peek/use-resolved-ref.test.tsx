import { act, render, screen, waitFor } from '@testing-library/react';
import { useEffect, useState } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { createFixtureServices } from '@/test/fixtures/services';
import type { RefResolver, ResolvedRef } from '../refs/types';
import { ShellServicesContext } from '../services';
import { useResolvedRef } from './use-resolved-ref';

const answer = (ref: string, over: Partial<ResolvedRef> = {}): ResolvedRef => ({
  ref,
  canonical_ref: ref,
  id: ref,
  module: 'crm',
  entity_type: 'company',
  title: ref,
  chip_state: 'active',
  state: 'active',
  url: null,
  ...over,
});

function Probe({ refs, start }: { refs: RefResolver; start: string }) {
  const services = { ...createFixtureServices({ role: 'admin' }), refs };
  return (
    <ShellServicesContext value={services}>
      <Chain start={start} />
    </ShellServicesContext>
  );
}

function Chain({ start }: { start: string }) {
  const [ref, setRef] = useState(start);
  const state = useResolvedRef(ref, setRef);
  return (
    <div>
      <p data-testid="ref">{ref}</p>
      <p data-testid="status">
        {state.status === 'ready' ? `${state.status}:${state.resolved.state}` : state.status}
      </p>
      {state.status === 'error' && <button onClick={state.retry}>retry</button>}
    </div>
  );
}

describe('useResolvedRef', () => {
  it('keeps the time anchor of an aliased ref', async () => {
    const refs: RefResolver = {
      resolve: (ref) =>
        Promise.resolve(
          ref.startsWith('OLD-')
            ? answer(ref, { canonical_ref: 'M-41', redirected_from: ref })
            : answer(ref),
        ),
    };
    render(<Probe refs={refs} start="OLD-41@12:34" />);
    await waitFor(() => {
      expect(screen.getByTestId('ref')).toHaveTextContent('M-41@12:34');
    });
  });

  it('keeps the fragment anchor of a merged ref', async () => {
    const refs: RefResolver = {
      resolve: (ref) =>
        Promise.resolve(
          ref.startsWith('C-12')
            ? answer(ref, { state: 'merged', canonical_ref: 'C-7' })
            : answer(ref),
        ),
    };
    render(<Probe refs={refs} start="C-12#u-311" />);
    await waitFor(() => {
      expect(screen.getByTestId('ref')).toHaveTextContent('C-7#u-311');
    });
  });

  it('lets the survivor carry its own anchor', async () => {
    const refs: RefResolver = {
      resolve: (ref) =>
        Promise.resolve(
          ref.startsWith('C-12')
            ? answer(ref, { state: 'merged', canonical_ref: 'M-7@00:05' })
            : answer(ref),
        ),
    };
    render(<Probe refs={refs} start="C-12@01:00" />);
    await waitFor(() => {
      expect(screen.getByTestId('ref')).toHaveTextContent('M-7@00:05');
    });
  });

  it('starts a new chain after an error: a retry may follow the full hop budget again', async () => {
    let failB = true;
    const moves: Record<string, string> = { 'ZZ-1': 'ZZ-2', 'ZZ-2': 'ZZ-3', 'ZZ-3': 'ZZ-4' };
    const resolve = vi.fn((ref: string) => {
      if (ref === 'ZZ-2' && failB) return Promise.reject(new Error('down'));
      const to = moves[ref];
      return Promise.resolve(
        to ? answer(ref, { state: 'merged', canonical_ref: to, title: null }) : answer(ref),
      );
    });
    render(<Probe refs={{ resolve }} start="ZZ-1" />);
    await waitFor(() => {
      expect(screen.getByTestId('status')).toHaveTextContent('error');
    });
    failB = false;
    act(() => {
      screen.getByRole('button', { name: 'retry' }).click();
    });
    await waitFor(() => {
      expect(screen.getByTestId('status')).toHaveTextContent('ready:active');
    });
    expect(screen.getByTestId('ref')).toHaveTextContent('ZZ-4');
  });

  it('starts a fresh chain when the ref changes while a hop is pending', async () => {
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const refs: RefResolver = {
      resolve: async (ref) => {
        if (ref === 'C-1') return answer(ref, { state: 'merged', canonical_ref: 'C-2' });
        if (ref === 'C-2') {
          await gate; // the first chain stalls here, one hop in
          return answer(ref);
        }
        // The new ref merges into C-1's chain start: one legitimate hop, then C-1 resolves.
        if (ref === 'C-9') return answer(ref, { state: 'merged', canonical_ref: 'C-1' });
        return answer(ref);
      },
    };
    let jump: (ref: string) => void = () => undefined;
    function Jumper() {
      const [ref, setRef] = useState('C-1');
      useEffect(() => {
        jump = setRef;
      }, []);
      const state = useResolvedRef(ref, setRef);
      return (
        <p data-testid="out">
          {ref}:{state.status === 'ready' ? state.resolved.state : state.status}
        </p>
      );
    }
    const services = { ...createFixtureServices({ role: 'admin' }), refs };
    render(
      <ShellServicesContext value={services}>
        <Jumper />
      </ShellServicesContext>,
    );
    await waitFor(() => {
      expect(screen.getByTestId('out')).toHaveTextContent('C-2:loading');
    });
    act(() => {
      jump('C-9');
    });
    // C-9 -> C-1 -> C-2 is a legitimate chain for the new ref; C-1 must not count as visited.
    await waitFor(() => {
      expect(screen.getByTestId('out')).toHaveTextContent('C-2:loading');
    });
    release();
    await waitFor(() => {
      expect(screen.getByTestId('out')).toHaveTextContent('C-2:active');
    });
  });

  it('ends a two-ref cycle in unavailable when the answers are not canonical and the host canonicalizes', async () => {
    const calls: string[] = [];
    const resolve = vi.fn((ref: string) => {
      calls.push(ref);
      const key = ref.toUpperCase();
      if (key === 'ZZ-1')
        return Promise.resolve(answer(ref, { state: 'merged', canonical_ref: 'zz-2' }));
      if (key === 'ZZ-2')
        return Promise.resolve(answer(ref, { state: 'merged', canonical_ref: 'zz-1' }));
      return Promise.resolve(answer(ref));
    });
    function Canonicalizing() {
      const [ref, setRef] = useState('ZZ-1');
      // The router writes the canonical form of what it is given into the URL.
      const state = useResolvedRef(ref, (next) => {
        setRef(next.toUpperCase());
      });
      return (
        <p data-testid="out">{state.status === 'ready' ? state.resolved.state : state.status}</p>
      );
    }
    const services = { ...createFixtureServices({ role: 'admin' }), refs: { resolve } };
    render(
      <ShellServicesContext value={services}>
        <Canonicalizing />
      </ShellServicesContext>,
    );
    await waitFor(() => {
      expect(screen.getByTestId('out')).toHaveTextContent('unavailable');
    });
    expect(calls.length).toBeLessThan(8);
  });
});
