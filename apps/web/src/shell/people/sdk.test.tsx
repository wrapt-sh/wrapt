import { Avatar } from '@wrapt/ui';
import { act, screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { required } from '@/mocks/test-helpers';
import type { Person } from './api';
import { PersonAvatar, PersonChip, PersonName, usePeopleLookup, usePerson } from '../sdk';
import { personQuery } from './queries';
import { ines, peopleApp, systemId, tom } from './test-helpers';

function PersonState({ id }: { id: string }) {
  const { person, isLoading } = usePerson(id);
  return (
    <output>{isLoading ? 'Loading person' : (person?.display_name ?? 'Unknown person')}</output>
  );
}

describe('people SDK facade', () => {
  it('uses bootstrap synchronously for the signed-in person without a request', async () => {
    const app = await peopleApp();
    await app.mount(<PersonState id={app.services.user.id} />);
    expect(screen.getByRole('status')).toHaveTextContent('Maya Lind');
    expect(app.rest.requests).toHaveLength(0);
  });

  it('resolves other people through the shared data layer and renders names and chips without requiring a Suspense boundary', async () => {
    const app = await peopleApp();
    await app.mount(
      <>
        <PersonState id={tom.id} />
        <PersonName userId={tom.id} />
        <PersonChip userId={tom.id} />
      </>,
    );
    await waitFor(() => {
      expect(screen.getAllByText('Tom Becker')).toHaveLength(3);
    });
  });
});

describe('PersonAvatar SDK facade', () => {
  it.each([null, undefined])(
    'renders nothing for an unassigned %s without a request',
    async (userId) => {
      const app = await peopleApp();
      const view = await app.mount(<PersonAvatar userId={userId} />);
      expect(view.container).toBeEmptyDOMElement();
      expect(app.rest.requests).toHaveLength(0);
    },
  );

  it.each(['sm', 'lg'] as const)('keeps a neutral %s circle while loading', async (size) => {
    const app = await peopleApp();
    app.rest.hold = true;
    const view = await app.mount(<PersonAvatar userId={tom.id} size={size} className="assignee" />);
    await waitFor(() => {
      expect(app.rest.pending).toHaveLength(1);
    });
    const placeholder = view.container.querySelector('[data-person-avatar="loading"]');
    expect(placeholder).toBeEmptyDOMElement();
    expect(placeholder).toHaveClass(
      'bg-sunken',
      'rounded-full',
      'assignee',
      size === 'sm' ? 'size-5' : 'size-[26px]',
    );
    expect(placeholder).toHaveAttribute('aria-hidden', 'true');
    expect(view.container.querySelector('[data-avatar]')).toBeNull();
  });

  it('keeps the rounded square of a thread chat message while loading and once resolved', async () => {
    const app = await peopleApp();
    app.rest.hold = true;
    const view = await app.mount(
      <PersonAvatar userId={tom.id} shape="square" className="size-4.5 text-[8px]" />,
    );
    await waitFor(() => {
      expect(app.rest.pending).toHaveLength(1);
    });
    const placeholder = view.container.querySelector('[data-person-avatar="loading"]');
    expect(placeholder).toHaveClass('rounded-xs', 'size-4.5', 'text-[8px]');
    expect(placeholder).not.toHaveClass('rounded-full', 'size-5', 'text-[8.5px]');
    act(() => {
      required(app.rest.pending[0]).resolve(Response.json({ items: [tom] }));
    });
    const avatar = await screen.findByTitle('Tom Becker');
    expect(avatar).toHaveAttribute('data-shape', 'square');
    expect(avatar).toHaveClass('size-4.5', 'text-[8px]');
    expect(avatar).not.toHaveClass('size-5', 'text-[8.5px]');
  });

  it('resolves initials, id hue and native name title without a Suspense boundary', async () => {
    const app = await peopleApp();
    await app.mount(
      <>
        <PersonAvatar userId={tom.id} size="lg" className="assignee" />
        <span data-testid="reference">
          <Avatar name={tom.display_name} seed={tom.id} />
        </span>
      </>,
    );
    const avatar = await screen.findByTitle('Tom Becker');
    expect(avatar).toHaveAttribute('data-initials', 'TB');
    expect(avatar).toHaveClass('size-[26px]', 'text-[10px]', 'assignee');
    expect(avatar).toHaveAttribute('aria-hidden', 'true');
    expect(avatar.style.getPropertyValue('--av-h')).toBe(
      screen
        .getByTestId('reference')
        .querySelector<HTMLElement>('[data-avatar]')
        ?.style.getPropertyValue('--av-h'),
    );
  });

  it('uses an outlined small question mark only after the server reports an invisible person', async () => {
    const app = await peopleApp();
    await app.mount(<PersonAvatar userId="invisible" />);
    const avatar = await screen.findByTitle('Unknown person');
    expect(avatar).toHaveTextContent('?');
    expect(avatar).toHaveClass(
      'size-5',
      'text-[8.5px]',
      'bg-sunken',
      'text-fg-2',
      'shadow-[inset_0_0_0_1px_var(--line-2)]',
    );
    expect(avatar).toHaveAttribute('aria-hidden', 'true');
    expect(avatar).not.toHaveAttribute('data-avatar');
    expect(app.rest.requests).toHaveLength(1);
  });

  it('resolves self and the system avatar without a request', async () => {
    const app = await peopleApp();
    await app.mount(
      <>
        <PersonAvatar userId={app.services.user.id} />
        <PersonAvatar userId={systemId} />
      </>,
    );
    expect(await screen.findByTitle('Maya Lind')).toHaveAttribute('data-initials', 'ML');
    expect(await screen.findByTitle('Wrapt')).toHaveAttribute('data-initials', 'W');
    expect(app.rest.requests).toHaveLength(0);
  });

  // OS5c-3: the console's viewers are handles; their tooltip says who and what they may do.
  it('finds a person by handle and names the avatar with what describe says', async () => {
    const app = await peopleApp();
    await app.mount(
      <PersonAvatar handle="@tom" describe={(name) => `${name}: read-only`} size="sm" />,
    );
    const avatar = await screen.findByRole('img', { name: 'Tom Becker: read-only' });
    expect(avatar).toHaveAttribute('title', 'Tom Becker: read-only');
    expect(avatar).toHaveAttribute('data-initials', 'TB');
    expect(new URL(required(app.rest.requests[0]).url).searchParams.get('handles')).toBe('@tom');
  });

  it('removes an earlier name and tooltip when a refresh fails', async () => {
    const app = await peopleApp();
    await app.mount(<PersonAvatar userId={tom.id} />);
    await screen.findByTitle('Tom Becker');
    app.rest.fail = true;
    await act(() =>
      app.queryClient.refetchQueries({ queryKey: personQuery(app.api, tom.id).queryKey }),
    );
    expect(await screen.findByTitle('Name unavailable')).toHaveClass('bg-sunken');
    expect(screen.queryByTitle('Tom Becker')).toBeNull();
    expect(screen.queryByTitle('Unknown person')).toBeNull();
  });
});

type Lookup = { people: ReadonlyMap<string, Person | null>; isLoading: boolean };
function LookupState({
  ids,
  report,
}: {
  ids: readonly (string | null | undefined)[];
  report: (state: Lookup) => void;
}) {
  const state = usePeopleLookup(ids);
  report(state);
  return <output>{state.isLoading ? 'Loading people' : 'People ready'}</output>;
}
function latest(report: ReturnType<typeof vi.fn<(state: Lookup) => void>>) {
  const state = report.mock.lastCall?.[0];
  if (!state) throw new Error('Missing people lookup result');
  return state;
}

describe('usePeopleLookup SDK facade', () => {
  it('batches three distinct ids once, ignores unassigned ids and shares person queries with usePerson', async () => {
    const app = await peopleApp();
    const omar = {
      ...tom,
      id: '0192f3a0-0000-7000-8000-000000000005',
      handle: '@omar',
      display_name: 'Omar Haddad',
    };
    app.rest.people = [tom, ines, omar];
    const report = vi.fn<(state: Lookup) => void>();
    await app.mount(
      <>
        <LookupState ids={[tom.id, ines.id, omar.id, tom.id, null, undefined]} report={report} />
        <PersonState id={tom.id} />
      </>,
    );
    await screen.findByText('People ready');
    expect(latest(report).people).toEqual(
      new Map([
        [tom.id, tom],
        [ines.id, ines],
        [omar.id, omar],
      ]),
    );
    expect(app.rest.requests).toHaveLength(1);
    expect(
      new Set(new URL(app.rest.requests[0]?.url ?? '').searchParams.get('ids')?.split(',')),
    ).toEqual(new Set([tom.id, ines.id, omar.id]));
    expect(app.queryClient.getQueryData(personQuery(app.api, tom.id).queryKey)).toEqual(tom);
  });

  it('returns self and system synchronously without a request', async () => {
    const app = await peopleApp();
    const report = vi.fn<(state: Lookup) => void>();
    await app.mount(<LookupState ids={[app.services.user.id, systemId]} report={report} />);
    expect(latest(report).isLoading).toBe(false);
    expect(latest(report).people.get(app.services.user.id)?.display_name).toBe('Maya Lind');
    expect(latest(report).people.get(systemId)?.display_name).toBe('Wrapt');
    expect(app.rest.requests).toHaveLength(0);
  });

  it('distinguishes pending entries from server-confirmed null for invisible people', async () => {
    const app = await peopleApp();
    app.rest.hold = true;
    const report = vi.fn<(state: Lookup) => void>();
    await app.mount(<LookupState ids={[tom.id, 'invisible']} report={report} />);
    await waitFor(() => {
      expect(app.rest.pending).toHaveLength(1);
    });
    expect(latest(report).isLoading).toBe(true);
    expect(latest(report).people.size).toBe(0);
    act(() => {
      app.rest.pending[0]?.resolve(Response.json({ items: [tom] }));
    });
    await screen.findByText('People ready');
    expect(latest(report).people.get(tom.id)).toEqual(tom);
    expect(latest(report).people.has('invisible')).toBe(true);
    expect(latest(report).people.get('invisible')).toBeNull();
  });

  it('returns an empty ready map for an unassigned set without a request', async () => {
    const app = await peopleApp();
    const report = vi.fn<(state: Lookup) => void>();
    await app.mount(<LookupState ids={[null, undefined]} report={report} />);
    expect(latest(report)).toEqual({ people: new Map(), isLoading: false });
    expect(app.rest.requests).toHaveLength(0);
  });
});
