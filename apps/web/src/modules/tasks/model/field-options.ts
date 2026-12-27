import { z } from 'zod';

// FieldDefDto.options is arbitrary JSON, so narrow only the options understood by the UI.
const schema = z
  .object({
    choices: z.array(z.string()).optional().catch(undefined),
    allow_other: z.boolean().optional().catch(undefined),
    visible_if: z
      .object({ field: z.string(), in: z.array(z.unknown()) })
      .nullish()
      .catch(undefined),
    integer: z.boolean().optional().catch(undefined),
    min: z.number().nullish().catch(undefined),
    max: z.number().nullish().catch(undefined),
    max_len: z.number().int().nonnegative().nullish().catch(undefined),
    max_lines: z.number().int().positive().nullish().catch(undefined),
    prefixes: z.array(z.string()).optional().catch(undefined),
  })
  .catch({});

export const fieldOptions = (value: unknown) => schema.parse(value);
