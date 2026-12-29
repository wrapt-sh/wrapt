import { defaultTopicsFor } from '@wrapt/api-client/realtime';
import { describe, expect, it } from 'vitest';
import { directoryPeekQuery } from './directory-api';

describe('the read of a contact', () => {
  it('follows the live changes of that contact', () => {
    expect(defaultTopicsFor(directoryPeekQuery('P-214').queryKey)).toEqual(['entity:P-214']);
  });
});
