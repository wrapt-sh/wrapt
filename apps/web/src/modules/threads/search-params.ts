import { z } from 'zod';
import { isThreadAgent } from './format';

/**
 * The URL state of the thread routes (AG6b D3, ADR-0026): `mode` is the Chat | Console view, `new`
 * is the phone's composer step (and redirects on desktop), `task` and `title` link a task in the
 * new-thread composer and `from` prefills it from a thread. `owner=me` and `agent` filter the list
 * (threads-composer D3); `info=1` opens the Info panel (D12), so a reload or a shared link keeps it and Back closes it. `peek` and the other
 * shell keys belong to the root route.
 */
export const threadSearchSchema = z.object({
  mode: z.enum(['chat', 'console']).optional().catch(undefined),
  new: z
    .union([z.literal(1), z.literal('1'), z.literal(true), z.literal('true')])
    .transform(() => 1 as const)
    .optional()
    .catch(undefined),
  task: z.string().optional().catch(undefined),
  title: z.string().optional().catch(undefined),
  /** `TH-n`: prefill the new-thread composer from that thread's first message and settings. */
  from: z
    .string()
    .transform((value) => (/^TH-\d+$/i.test(value) ? value.toUpperCase() : undefined))
    .optional()
    .catch(undefined),
  /** The list shows only the viewer's threads (`owner=me`; the API gets the viewer's id). */
  owner: z.literal('me').optional().catch(undefined),
  /**
   * The list's agent include-list (`agent=claude`, or several): only these agents' threads. Absent
   * means every agent. The API gets it as the repeatable `agent` parameter. An id the API does not
   * know is dropped, so a stale or hand-edited link still loads the list (the API would answer 422).
   */
  agent: z
    .union([z.string(), z.array(z.string())])
    .transform((value) => {
      const ids = (Array.isArray(value) ? value : [value]).filter(isThreadAgent);
      const unique = [...new Set(ids)];
      return unique.length > 0 ? unique : undefined;
    })
    .optional()
    .catch(undefined),
  /** The Info panel is open (hidden by default at every width). */
  info: z
    .union([z.literal(1), z.literal('1'), z.literal(true), z.literal('true')])
    .transform(() => 1 as const)
    .optional()
    .catch(undefined),
  /**
   * The subagent view (TC7): the tool-use id of one subagent of the thread. When set, the route
   * shows that subagent's read-only transcript instead of the chat; the id is never shown.
   */
  subagent: z.string().optional().catch(undefined),
});

export type ThreadSearch = z.infer<typeof threadSearchSchema>;
