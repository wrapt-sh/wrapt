import { describe, expect, it } from 'vitest';
import { personLabel, peopleOptions } from './people';
describe('people labels (ID2 adapter)', () => {
  const viewer = { id: 'maya', name: 'Maya Reed' };
  const known = [{ id: 'tom', name: 'Tom Vale' }];
  it('labels the viewer, unassigned, known people and unknown ids', () => {
    expect(personLabel(viewer.id, viewer, known)).toBe('Me');
    expect(personLabel(null, viewer, known)).toBe('Unassigned');
    expect(personLabel(undefined, viewer, known)).toBe('Unassigned');
    expect(personLabel('tom', viewer, known)).toBe('Tom Vale');
    expect(personLabel('unknown-id', viewer, known)).toBe('Unknown person');
  });
  it('reads display names from a directory lookup and never echoes a missing id', () => {
    const people = new Map([
      ['tom', { display_name: 'Tom Becker' }],
      ['invisible', null],
    ]);
    expect(personLabel('tom', viewer, people)).toBe('Tom Becker');
    for (const id of ['unknown-id', 'invisible']) {
      expect(personLabel(id, viewer, people)).toBe('Unknown person');
      expect(personLabel(id, viewer, people)).not.toBe(id);
    }
  });
  it('offers unassigned, the viewer and only people seen on loaded tasks, without duplicates', () => {
    expect(peopleOptions(viewer, ['tom', 'maya', null, 'tom', 'new'], known)).toEqual([
      { id: null, label: 'Unassigned' },
      { id: 'maya', label: 'Me' },
      { id: 'tom', label: 'Tom Vale' },
      { id: 'new', label: 'Unknown person' },
    ]);
  });
});
