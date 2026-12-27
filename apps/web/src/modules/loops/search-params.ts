import { z } from 'zod';

/**
 * The URL state of the Loops routes (AG7b D3, ADR-0026): `new` opens the loop dialog and
 * `template` preselects a template in it; `review` focuses a proposal in the review section.
 * Every field is `.catch()`-safe. `peek` and the other shell keys belong to the root route.
 */
export const loopSearchSchema = z.object({
  new: z
    .union([z.literal(1), z.literal('1'), z.literal(true), z.literal('true')])
    .transform(() => 1 as const)
    .optional()
    .catch(undefined),
  template: z.string().optional().catch(undefined),
  /** The first instructions of a new loop, such as the text of a thread's composer. */
  prompt: z.string().optional().catch(undefined),
  review: z.string().optional().catch(undefined),
});

export type LoopSearch = z.infer<typeof loopSearchSchema>;

/** The run page has no URL state of its own. */
export const runSearchSchema = z.object({});
