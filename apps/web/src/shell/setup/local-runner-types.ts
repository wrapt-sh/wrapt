import type { Paths } from '@wrapt/api-client/client';

/**
 * The local-runner contract of OV2 (`/api/v1/admin/local-runner`, ADR-0123 section 3), taken from
 * the generated schema so the web cannot drift from it (it did once: `reasons` are objects).
 */
type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;

/**
 * `GET /api/v1/admin/local-runner`, and the answer of enable and disable. `reasons` are
 * `{ code, message }` objects: a stable code and a sentence for people.
 */
export type LocalRunnerStatus = Json<Paths['/api/v1/admin/local-runner']['get']['responses'][200]>;

/** One reason the local runner is refused. */
export type LocalRunnerRefusal = LocalRunnerStatus['reasons'][number];

/** Where the managed host-worktree runner is: off, or on its way. */
export type LocalRunnerState = LocalRunnerStatus['state'];

/** The body of `POST /api/v1/admin/local-runner:enable`: the person's acknowledgement. */
export interface LocalRunnerEnableBody {
  acknowledge: true;
}
