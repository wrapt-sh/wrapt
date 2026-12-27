import { describe, expect, it } from 'vitest';
import { parsePastedRef } from './paste-ref';

const ORIGIN = 'https://wrapt.example';

describe('parsePastedRef (BD4 T4)', () => {
  it('reads a bare key and a wiki link', () => {
    expect(parsePastedRef('T-205', ORIGIN)).toBe('T-205');
    expect(parsePastedRef('  t-205\n', ORIGIN)).toBe('T-205');
    expect(parsePastedRef('[[T-205]]', ORIGIN)).toBe('T-205');
    expect(parsePastedRef('[[ N-12 ]]', ORIGIN)).toBe('N-12');
    expect(parsePastedRef('AB-7', ORIGIN)).toBe('AB-7');
  });

  it('reads the link to an entity of this app', () => {
    expect(parsePastedRef('https://wrapt.example/tasks/T-205', ORIGIN)).toBe('T-205');
    expect(parsePastedRef('https://wrapt.example/tasks/T-205?peek=N-1', ORIGIN)).toBe('T-205');
  });

  it('leaves other text and foreign links alone', () => {
    expect(parsePastedRef('see T-205 today', ORIGIN)).toBeUndefined();
    expect(parsePastedRef('T-0', ORIGIN)).toBeUndefined();
    expect(parsePastedRef('B-3', ORIGIN)).toBeUndefined();
    expect(parsePastedRef('https://other.example/tasks/T-205', ORIGIN)).toBeUndefined();
    expect(parsePastedRef('https://wrapt.example/tasks', ORIGIN)).toBeUndefined();
    expect(parsePastedRef('', ORIGIN)).toBeUndefined();
  });
});
