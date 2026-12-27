import { required } from '@/mocks/test-helpers';
import { errorFrame, resyncFrame } from '@wrapt/api-client/realtime/testing';
import { act, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { clearClientState } from '@/data/session';
import { PersonName, usePersonName } from './PersonName';
import { PersonChip } from './PersonChip';
import { personQuery, personByHandleQuery, peopleSearchQuery } from './queries';
import { getPeopleLoader } from './loader';
import { ines, peopleApp, systemId, tom } from './test-helpers';

afterEach(() => {
  vi.useRealTimers();
});
describe('PersonName @SHL-FR-31', () => {
  it('uses bootstrap for self and Wrapt for system without a request, including agent attribution', async () => {
    const app = await peopleApp();
    await app.mount(
      <>
        <PersonName userId={app.services.user.id} />
        <PersonName userId={app.services.user.id} actorKind="agent" />
        <PersonName userId={systemId} />
      </>,
    );
    expect(await screen.findByText(app.services.user.name)).toBeVisible();
    expect(screen.getByText(`Agent for ${app.services.user.name}`)).toBeVisible();
    expect(screen.getByText('Wrapt')).toBeVisible();
    expect(app.rest.requests).toHaveLength(0);
  });
  it('exposes a fixed-width Loading name skeleton, then resolves another person', async () => {
    const app = await peopleApp();
    app.rest.hold = true;
    await app.mount(<PersonName userId={tom.id} />);
    expect(await screen.findByText('Loading name')).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveClass('w-24');
    await waitFor(() => {
      expect(app.rest.pending).toHaveLength(1);
    });
    act(() => {
      required(app.rest.pending[0]).resolve(Response.json({ items: [tom] }));
    });
    expect(await screen.findByText('Tom Becker')).toBeVisible();
  });
  it('shows the inactive suffix muted and renders a non-link chip with avatar and handle title', async () => {
    const app = await peopleApp();
    app.rest.people = [{ ...tom, active: false }];
    const view = await app.mount(<PersonChip userId={tom.id} />);
    expect(await screen.findByText('Tom Becker')).toBeVisible();
    expect(screen.getByText('(inactive)')).toHaveClass('text-fg-3');
    expect(view.container.querySelector('[data-avatar]')).toHaveAttribute('data-initials', 'TB');
    expect(view.container.querySelector('[data-avatar]')).toHaveClass('size-5', 'text-[8.5px]');
    expect(view.container.querySelector('[data-avatar]')).toHaveAttribute('title', 'Tom Becker');
    expect(screen.getByTitle('@tom')).toHaveClass('gap-[7px]');
    expect(screen.getByTitle('@tom').closest('a,button')).toBeNull();
  });
  it('uses Unknown person for null and Name unavailable for an error, even with older data', async () => {
    const app = await peopleApp();
    await app.mount(
      <>
        <PersonName userId={tom.id} />
        <PersonName userId="missing" />
      </>,
    );
    await screen.findByText('Tom Becker');
    expect(await screen.findByText('Unknown person')).toBeVisible();
    app.rest.fail = true;
    await act(async () => {
      await app.queryClient.refetchQueries({ queryKey: personQuery(app.api, tom.id).queryKey });
    });
    expect(await screen.findByText('Name unavailable')).toBeVisible();
    expect(screen.queryByText('Tom Becker')).toBeNull();
  });
  it('resolves chips by handle and keeps the typed handle title when unknown', async () => {
    const app = await peopleApp();
    await app.mount(
      <>
        <PersonChip handle="ines" />
        <PersonChip handle="ghost" />
      </>,
    );
    expect(await screen.findByText('Ines Moreau')).toBeVisible();
    expect(screen.getByTitle('@ines')).toBeVisible();
    expect(await screen.findByText('Unknown person')).toBeVisible();
    expect(screen.getByTitle('@ghost')).toBeVisible();
  });
  it('sign-out after rendering only bootstrap names leaves no people queries', async () => {
    const app = await peopleApp();
    await app.mount(<PersonName userId={app.services.user.id} />);
    await screen.findByText(app.services.user.name);
    await act(() => clearClientState());
    expect(app.queryClient.getQueryCache().getAll()).toHaveLength(0);
  });
  it('builds canonical aux keys with five-minute freshness and thirty-minute retention', async () => {
    const { api } = await peopleApp();
    expect(personQuery(api, tom.id).queryKey).toEqual(['shell', 'aux', 'person', { id: tom.id }]);
    expect(personByHandleQuery(api, 'TOM').queryKey).toEqual([
      'shell',
      'aux',
      'person-handle',
      { handle: '@tom' },
    ]);
    const search = peopleSearchQuery(api, { q: 'to', includeInactive: false, limit: 6 });
    expect(search.queryKey).toEqual([
      'shell',
      'aux',
      'people',
      { q: 'to', includeInactive: false, limit: 6 },
    ]);
    for (const query of [personQuery(api, tom.id), personByHandleQuery(api, '@tom'), search]) {
      expect(query).toMatchObject({
        staleTime: 300_000,
        gcTime: 1_800_000,
        refetchInterval: 300_000,
      });
    }
  });
});

describe('people access changes through real realtime wiring @SHL-FR-31', () => {
  for (const reason of ['graph_changed', 'acl_changed', 'generation'] as const) {
    const signal = (app: Awaited<ReturnType<typeof peopleApp>>) => {
      if (reason === 'generation')
        app.socket.emit(
          errorFrame({ code: 'forbidden', sub: required(app.socket.subId('user:me')) }),
        );
      else app.socket.emit(resyncFrame({ reason }));
    };
    it(`${reason}: clears an observed name before the post-change read and never renders it again`, async () => {
      const app = await peopleApp({ guest: true, realtime: true });
      const renders: string[] = [];
      function Probe() {
        const result = usePersonName(ines.id);
        renders.push(result.name);
        return <PersonName userId={ines.id} />;
      }
      await app.mount(<Probe />);
      await screen.findByText('Ines Moreau');
      app.rest.people = [];
      app.rest.hold = true;
      const after = renders.length;
      act(() => {
        signal(app);
      });
      expect(await screen.findByText('Loading name')).toBeInTheDocument();
      await waitFor(() => {
        expect(app.rest.pending.length).toBeGreaterThan(0);
      });
      app.rest.hold = false;
      act(() => {
        for (const p of app.rest.pending) p.resolve(Response.json({ items: [] }));
      });
      expect(await screen.findByText('Unknown person')).toBeVisible();
      expect(renders.slice(after)).not.toContain('Ines Moreau');
    });
    it(`${reason}: discards an old batch arriving after the frame and reruns its waiter`, async () => {
      const app = await peopleApp({ guest: true, realtime: true });
      app.rest.hold = true;
      await app.mount(<PersonName userId={ines.id} />);
      await waitFor(() => {
        expect(app.rest.pending).toHaveLength(1);
      });
      const old = required(app.rest.pending[0]);
      const after = app.rest.requests.length;
      act(() => {
        signal(app);
      });
      await waitFor(() => {
        expect(app.rest.requests.length).toBeGreaterThan(after);
      });
      act(() => {
        old.resolve(Response.json({ items: [ines] }));
        for (const p of app.rest.pending.slice(1)) p.resolve(Response.json({ items: [] }));
      });
      expect(await screen.findByText('Unknown person')).toBeVisible();
      expect(screen.queryByText('Ines Moreau')).toBeNull();
    });
    it(`${reason}: a failed post-change read shows Name unavailable and removes unobserved people`, async () => {
      const app = await peopleApp({ guest: true, realtime: true });
      await app.mount(<PersonName userId={ines.id} />);
      await screen.findByText('Ines Moreau');
      await app.queryClient.query(personQuery(app.api, tom.id));
      await app.queryClient.query(personByHandleQuery(app.api, '@tom'));
      await app.queryClient.query(peopleSearchQuery(app.api, { q: 'to' }));
      app.rest.fail = true;
      act(() => {
        signal(app);
      });
      expect(await screen.findByText('Name unavailable')).toBeVisible();
      expect(screen.queryByText('Ines Moreau')).toBeNull();
      expect(app.queryClient.getQueryState(personQuery(app.api, tom.id).queryKey)).toBeUndefined();
      expect(
        app.queryClient.getQueryState(personByHandleQuery(app.api, '@tom').queryKey),
      ).toBeUndefined();
      expect(
        app.queryClient.getQueryState(peopleSearchQuery(app.api, { q: 'to' }).queryKey),
      ).toBeUndefined();
    });
  }
  it('sign-out removes every people query and empties the loader, including pending work', async () => {
    const app = await peopleApp({ realtime: true });
    await app.mount(<PersonName userId={tom.id} />);
    await screen.findByText('Tom Becker');
    await app.queryClient.query(personByHandleQuery(app.api, '@ines'));
    await app.queryClient.query(peopleSearchQuery(app.api, { q: 'in' }));
    app.rest.hold = true;
    const loader = getPeopleLoader(app.api);
    const pending = loader.load({ handle: '@omar' });
    const cancelled = expect(pending).rejects.toMatchObject({ name: 'AbortError' });
    await act(() => clearClientState());
    await cancelled;
    expect(app.queryClient.getQueryCache().getAll()).toHaveLength(0);
    expect(getPeopleLoader(app.api)).not.toBe(loader);
  });
});

describe('people freshness without events @SHL-FR-31', () => {
  it('refreshes a continuously mounted name, status and failure at minutes 5, 10 and 15; pending refresh keeps the name', async () => {
    vi.useFakeTimers();
    const app = await peopleApp();
    app.queryClient.setDefaultOptions({ queries: { retry: 2, retryDelay: (n) => 1000 * 2 ** n } });
    await app.mount(<PersonName userId={tom.id} />);
    await act(() => vi.advanceTimersByTimeAsync(10));
    expect(screen.getByText('Tom Becker')).toBeVisible();
    await act(() => vi.advanceTimersByTimeAsync(60_000));
    app.rest.people = [{ ...tom, display_name: 'Tom Adler' }];
    await act(() => vi.advanceTimersByTimeAsync(239_000));
    expect(screen.getByText('Tom Becker')).toBeVisible();
    app.rest.hold = true;
    await act(() => vi.advanceTimersByTimeAsync(1000));
    expect(screen.getByText('Tom Becker')).toBeVisible();
    app.rest.hold = false;
    await act(async () => {
      for (const p of app.rest.pending.splice(0))
        p.resolve(Response.json({ items: app.rest.people }));
      await vi.advanceTimersByTimeAsync(10);
    });
    expect(screen.getByText('Tom Adler')).toBeVisible();
    await act(() => vi.advanceTimersByTimeAsync(60_000));
    app.rest.people = [{ ...required(app.rest.people[0]), active: false }];
    await act(() => vi.advanceTimersByTimeAsync(240_010));
    expect(screen.getByText('(inactive)')).toBeVisible();
    await act(() => vi.advanceTimersByTimeAsync(60_000));
    app.rest.fail = true;
    await act(() => vi.advanceTimersByTimeAsync(244_000));
    expect(screen.getByText('Name unavailable')).toBeVisible();
    expect(screen.queryByText('Tom Adler')).toBeNull();
  });
});
