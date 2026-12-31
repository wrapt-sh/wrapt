import { describe, expect, it } from 'vitest';
import { anyOf, listed } from './things';

const word = (one: string) => ({ one, many: `${one}s` });

describe('the things a text names', () => {
  it('reads as a list, however many there are', () => {
    expect(listed([], 'or')).toBe('');
    expect(listed(['tasks'], 'and')).toBe('tasks');
    expect(listed(['tasks', 'notes'], 'and')).toBe('tasks and notes');
    expect(listed(['task', 'deal', 'note'], 'or')).toBe('task, deal or note');
  });

  it('takes one article for the list', () => {
    expect(anyOf(['task', 'deal', 'note', 'meeting'].map(word))).toBe(
      'a task, deal, note or meeting',
    );
    expect(anyOf(['thread', 'loop'].map(word))).toBe('a thread or loop');
  });
});
