import { createFileRoute, redirect } from '@tanstack/react-router';
import { z } from 'zod';

/**
 * `/threads/pool` was the Account pool tab. The pool is an Admin section now (ADR-0026, D11), so
 * an old link or bookmark replaces itself with `/admin/threads.pool`; a member lands on Admin's
 * no-access state, as for any Admin path.
 */
export const Route = createFileRoute('/threads/pool')({
  validateSearch: z.object({}),
  beforeLoad: () => {
    // eslint-disable-next-line @typescript-eslint/only-throw-error -- router control flow
    throw redirect({
      to: '/admin/$section',
      params: { section: 'threads.pool' },
      replace: true,
    });
  },
});
