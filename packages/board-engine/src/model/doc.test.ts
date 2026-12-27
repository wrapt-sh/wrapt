import { describe, expect, it } from 'vitest';
import {
  INIT_ORIGIN,
  LOCAL_ORIGIN,
  NORMALIZER_ORIGIN,
  createBoardDoc,
  getItems,
  getMeta,
} from './doc.ts';

describe('createBoardDoc', () => {
  it('has meta {v: 1, bg: dots} and an empty items map', () => {
    const doc = createBoardDoc();
    expect(getMeta(doc).toJSON()).toEqual({ v: 1, bg: 'dots' });
    expect(getItems(doc).size).toBe(0);
  });

  it('has distinct origins', () => {
    expect(new Set([LOCAL_ORIGIN, NORMALIZER_ORIGIN, INIT_ORIGIN]).size).toBe(3);
  });
});
