import type { LoopStatus, PauseCause } from './types';

/*
 * What the SPA shows the viewer (AG7b D5). There is no capability endpoint, so it derives them from
 * the owner and the role; the server stays the authority (403 `not_owner` is handled by the
 * screens). Pure and unit-tested.
 */

export interface Viewer {
  id: string;
  role: 'admin' | 'member' | 'guest';
}

/** The least of a loop these rules read. */
export interface LoopLike {
  owner_id: string;
  status: LoopStatus;
  paused?: { cause: PauseCause } | null;
}

/** The owner and admins manage a loop: edit, publish, pause, resume, archive, run, cancel. */
export const canManage = (loop: Pick<LoopLike, 'owner_id'>, me: Viewer): boolean =>
  me.role === 'admin' || (me.role !== 'guest' && loop.owner_id === me.id);

/** Any member who can write the loop may start a test run (AG7a: tests are open to members). */
export const canTest = (_loop: Pick<LoopLike, 'owner_id'>, me: Viewer): boolean =>
  me.role !== 'guest';

const isFrozen = (loop: LoopLike): boolean =>
  loop.status === 'paused' && loop.paused?.cause === 'frozen';

/** A loop paused by a freeze or by a move is resumed by an admin only (as the server decides). */
const adminOnlyResume = (loop: LoopLike): boolean =>
  loop.status === 'paused' && (loop.paused?.cause === 'frozen' || loop.paused?.cause === 'moving');

/** Resume: the owner or an admin; a frozen or moving loop only an admin. */
export const canResume = (loop: LoopLike, me: Viewer): boolean =>
  adminOnlyResume(loop) ? me.role === 'admin' : canManage(loop, me);

/** One button: whether to render it, whether it is disabled, and why (its tooltip). */
export interface Action {
  visible: boolean;
  disabled: boolean;
  primary: boolean;
  reason?: string;
}

export interface ActionContext {
  /** A run of the loop is `queued` or `running`. */
  runActive?: boolean;
  /** The sentence for a loop whose template or class cannot run here. */
  unavailable?: string | undefined;
}

export interface LoopActions {
  runNow: Action;
  test: Action;
  pause: Action;
  resume: Action;
  publish: Action;
  edit: Action;
  versions: Action;
  duplicate: Action;
  archive: Action;
}

const hidden: Action = { visible: false, disabled: false, primary: false };
const shown = (primary = false): Action => ({ visible: true, disabled: false, primary });
const blocked = (reason: string, primary = false): Action => ({
  visible: true,
  disabled: true,
  primary,
  reason,
});

const FROZEN = 'Frozen by an admin';

/** The detail header's actions per status and viewer (D7). */
export function loopActions(loop: LoopLike, me: Viewer, ctx: ActionContext = {}): LoopActions {
  const { status } = loop;
  const manage = canManage(loop, me);
  const test = canTest(loop, me);
  const frozen = isFrozen(loop);
  const archived = status === 'archived';

  let runNow = hidden;
  if (manage && (status === 'active' || status === 'paused')) {
    const primary = status === 'active';
    if (frozen) runNow = blocked(FROZEN, primary);
    else if (ctx.unavailable !== undefined) runNow = blocked(ctx.unavailable, primary);
    else if (ctx.runActive) runNow = blocked('A run of this loop is already in progress', primary);
    else runNow = shown(primary);
  }

  let testAction = hidden;
  if (test && !archived) {
    const primary = status === 'draft';
    if (frozen) testAction = blocked(FROZEN, primary);
    else if (ctx.unavailable !== undefined) testAction = blocked(ctx.unavailable, primary);
    else testAction = shown(primary);
  }

  const pause = manage && status === 'active' ? shown() : hidden;

  let resume = hidden;
  if (manage && status === 'paused') {
    resume = canResume(loop, me) ? shown() : blocked('Only an admin can resume a frozen loop');
  }

  let publish = hidden;
  if (manage && status === 'draft') {
    publish = ctx.unavailable === undefined ? shown() : blocked(ctx.unavailable);
  }

  return {
    runNow,
    test: testAction,
    pause,
    resume,
    publish,
    edit: manage && !archived ? shown() : hidden,
    versions: shown(),
    duplicate: test ? shown() : hidden,
    archive: manage && !archived ? shown() : hidden,
  };
}
