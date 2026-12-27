import { describe, expect, it } from 'vitest';
import { copyOf } from './copy';

describe('the names of the server steps', () => {
  it('are ours for a step this build knows', () => {
    expect(copyOf({ id: 'runner', title: 'x', description: 'y' })).toEqual({
      title: 'Where agents work',
      description: 'Each thread runs on a runner. Pick one now; add more later in Admin, Runners.',
    });
    expect(copyOf({ id: 'sign_in', title: 'x', description: 'y' }).title).toBe(
      'Sign-in and people',
    );
  });

  it("are the server's for any other", () => {
    expect(copyOf({ id: 'billing', title: 'Billing', description: 'Send mail.' })).toEqual({
      title: 'Billing',
      description: 'Send mail.',
    });
  });
});
