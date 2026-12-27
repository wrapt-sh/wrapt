import { screen, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { peopleApp, ines, tom } from './test-helpers';
import { usePeople } from './use-people';

function Names() {
  const people = usePeople();
  return (
    <>
      <p>{people.displayName(tom.id)}</p>
      <p>{people.displayName(ines.id)}</p>
      <p>{people.lookup(tom.id)?.handle ?? 'No handle yet'}</p>
    </>
  );
}

describe('legacy people facade @SHL-FR-31', () => {
  it('renders Loading name for several misses, then their names with one batch outside render', async () => {
    const app = await peopleApp();
    app.rest.hold = true;
    const errors = vi.spyOn(console, 'error');
    await app.mount(<Names />);
    expect(screen.getAllByText('Loading name')).toHaveLength(2);
    await waitFor(() => {
      expect(app.rest.requests).toHaveLength(1);
    });
    const url = new URL(app.rest.requests[0]?.url ?? '');
    expect(url.pathname).toBe('/api/v1/users:batchGet');
    expect(url.searchParams.get('ids')?.split(',').sort()).toEqual([tom.id, ines.id].sort());
    app.rest.pending[0]?.resolve(Response.json({ items: [tom, ines] }));
    expect(await screen.findByText('Tom Becker')).toBeVisible();
    expect(await screen.findByText('Ines Moreau')).toBeVisible();
    expect(screen.getByText('@tom')).toBeVisible();
    expect(app.rest.requests).toHaveLength(1);
    expect(errors.mock.calls.flat().join(' ')).not.toContain('Cannot update a component');
    errors.mockRestore();
  });

  it('lookup alone schedules a missing person and updates its subscriber', async () => {
    const app = await peopleApp();
    function Handle() {
      const people = usePeople();
      return <p>{people.lookup(tom.id)?.handle ?? 'Loading handle'}</p>;
    }
    await app.mount(<Handle />);
    expect(await screen.findByText('@tom')).toBeVisible();
    expect(app.rest.requests).toHaveLength(1);
  });

  it.each(['missing', 'failed'])(
    'uses the terminal wording for a %s lookup without a refetch loop',
    async (mode) => {
      const app = await peopleApp();
      app.rest.people = [];
      app.rest.fail = mode === 'failed';
      function Name() {
        return <p>{usePeople().displayName(tom.id)}</p>;
      }
      await app.mount(<Name />);
      expect(
        await screen.findByText(mode === 'failed' ? 'Name unavailable' : 'Unknown person'),
      ).toBeVisible();
      expect(app.rest.requests).toHaveLength(1);
    },
  );
});
