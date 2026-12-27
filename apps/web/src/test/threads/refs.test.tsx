import { screen, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { open, setupThreadsWorld } from './harness';

/* The TH ref in the shell (AG6b F2): /r/TH-n resolves to the thread. */
setupThreadsWorld();

describe('the TH ref', () => {
  it('resolves /r/TH-1 to /threads/TH-1', async () => {
    const { router } = await open('/r/TH-1');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/threads/TH-1');
    });
    expect(await screen.findByRole('heading', { level: 2 })).toHaveTextContent(
      'Quality Check: failing tests in PR comment',
    );
  });
});
