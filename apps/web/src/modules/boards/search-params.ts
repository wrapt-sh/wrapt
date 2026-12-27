import { z } from 'zod';

/**
 * The URL state of `/boards`: `new` opens the template picker (the palette command and the
 * "New board" links use `/boards?new=1`). Every field is `.catch()`-safe. `peek` and the other
 * shell keys belong to the root route.
 */
export const boardsSearchSchema = z.object({
  new: z
    .union([z.literal(1), z.literal('1'), z.literal(true), z.literal('true')])
    .transform(() => 1 as const)
    .optional()
    .catch(undefined),
});

export type BoardsSearch = z.infer<typeof boardsSearchSchema>;

/**
 * The URL state of a board page: `tag` is the tag filter of the find bar, a comma separated list
 * (`?tag=design,ship`); items without any of those tags are dimmed. `.catch()`-safe like the
 * others: anything that is not text reads as no filter.
 */
export const boardSearchSchema = z.object({
  tag: z.string().optional().catch(undefined),
});

export type BoardSearch = z.infer<typeof boardSearchSchema>;
