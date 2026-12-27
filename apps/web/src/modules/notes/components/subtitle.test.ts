import { describe, expect, it } from 'vitest';
import { notesSubtitle } from './subtitle';

describe('notesSubtitle', () => {
  it('counts pages, singular for one', () => {
    expect(notesSubtitle(13)).toBe('13 pages · agents read and write here too');
    expect(notesSubtitle(1)).toBe('1 page · agents read and write here too');
    expect(notesSubtitle(0)).toBe('0 pages · agents read and write here too');
  });
  it('drops the count when it is not known', () => {
    expect(notesSubtitle(undefined)).toBe('Agents read and write here too');
  });
});
