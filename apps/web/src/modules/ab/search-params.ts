import { z } from 'zod';
import { TABS } from './types';

/**
 * The URL state of the A/B routes (ADR-0026): `tab` is the list's tab (absent means Running, or
 * All when the open test is not running) and `new` opens the New A/B test modal (`c`, the
 * palette's *New A/B test*; `task` prefills its origin). Every field is `.catch()`-safe; `peek`
 * and the other shell keys belong to the root route.
 */
export const abSearchSchema = z.object({
  tab: z.enum(TABS).optional().catch(undefined),
  new: z
    .union([z.literal(1), z.literal('1'), z.literal(true), z.literal('true')])
    .transform(() => 1 as const)
    .optional()
    .catch(undefined),
  task: z.string().max(40).optional().catch(undefined),
  /** The task's title, the draft's name to start from (the task drawer's *Set up the A/B test*). */
  title: z.string().max(200).optional().catch(undefined),
});

export type AbSearch = z.infer<typeof abSearchSchema>;
