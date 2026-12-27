import { describe, expect, it } from 'vitest';
import { createPeopleDirectory } from './directory';
import { personQuery } from './queries';
import { peopleApp, tom } from './test-helpers';

describe('people directory @SHL-FR-31', () => {
  it('uses bootstrap for self and reads real names from the cache for legacy callers', async () => {
    const app = await peopleApp();
    const directory = createPeopleDirectory(app.services.user, app.api, app.queryClient);
    expect(directory.displayName(app.services.user.id)).toBe(app.services.user.name);
    expect(directory.displayName(app.services.user.id, 'agent')).toBe(
      `Agent for ${app.services.user.name}`,
    );
    expect(directory.lookup(tom.id)).toBeUndefined();
    expect(directory.displayName(tom.id)).toBe('Loading name');
    expect(app.queryClient.getQueryState(personQuery(app.api, tom.id).queryKey)).toBeUndefined();
    await app.queryClient.query(personQuery(app.api, tom.id));
    expect(directory.lookup(tom.id)).toEqual({ name: 'Tom Becker', handle: '@tom' });
    expect(directory.displayName(tom.id, 'agent')).toBe('Agent for Tom Becker');
    expect(createPeopleDirectory(app.services.user).displayName(tom.id)).toBe('Tom Becker');
    expect(directory.displayName('missing')).toBe('Loading name');
    await app.queryClient.query(personQuery(app.api, 'missing'));
    expect(directory.displayName('missing')).toBe('Unknown person');
  });
});
