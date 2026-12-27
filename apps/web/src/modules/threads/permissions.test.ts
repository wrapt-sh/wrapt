import { describe, expect, it } from 'vitest';
import {
  canEditContext,
  canContinueOnRunner,
  canEditMembers,
  canManage,
  canParticipate,
  lifecycleActions,
  memberRole,
} from './permissions';
import type { Thread, ThreadStatus } from './types';

const owner = { id: 'u-owner', role: 'member' };
const admin = { id: 'u-admin', role: 'admin' };
const other = { id: 'u-other', role: 'member' };

const thread = (status: ThreadStatus, extra: Partial<Thread> = {}) =>
  ({ owner_id: 'u-owner', status, handover: null, members: [], ...extra }) as Pick<
    Thread,
    'owner_id' | 'status' | 'handover' | 'members'
  >;

describe('lifecycleActions', () => {
  it.each([
    ['running', ['suspend', 'finish', 'keepAwake', 'private', 'handover', 'stop']],
    ['idle', ['suspend', 'finish', 'keepAwake', 'private', 'handover', 'stop']],
    ['suspended', ['resume', 'finish', 'private', 'handover']],
    ['failed', ['retry']],
    ['provisioning', ['keepAwake', 'private', 'handover', 'stop']],
    ['resuming', ['keepAwake', 'private', 'handover', 'stop']],
    ['queued', ['suspend', 'finish', 'private', 'handover', 'stop']],
    ['done', []],
  ] as const)('offers the owner of a %s thread %j', (status, expected) => {
    expect(lifecycleActions(thread(status), owner)).toEqual(expected);
  });

  it('offers administrators the same as the owner', () => {
    expect(lifecycleActions(thread('running'), admin)).toEqual(
      lifecycleActions(thread('running'), owner),
    );
  });

  describe('for a collaborator who is not an administrator (backend `drives`)', () => {
    const members: Thread['members'] = [
      { user_id: 'u-other', role: 'collaborator', added_at: '2026-10-25T10:00:00Z' },
    ];
    it.each([
      ['running', ['suspend']],
      ['idle', ['suspend']],
      ['queued', ['suspend']],
      ['suspended', ['resume']],
      ['failed', []],
      ['provisioning', []],
      ['resuming', []],
      ['done', []],
    ] as const)('offers a %s thread %j and nothing owner-only', (status, expected) => {
      expect(lifecycleActions(thread(status, { members }), other)).toEqual(expected);
    });
  });

  it('offers nothing to viewers and other people', () => {
    const viewer: Thread['members'] = [
      { user_id: 'u-other', role: 'viewer', added_at: '2026-10-25T10:00:00Z' },
    ];
    expect(lifecycleActions(thread('running', { members: viewer }), other)).toEqual([]);
    expect(lifecycleActions(thread('running'), other)).toEqual([]);
  });

  it('does not offer a handover while one is pending', () => {
    const handover = { phase: 'requested' } as NonNullable<Thread['handover']>;
    expect(lifecycleActions(thread('running', { handover }), owner)).not.toContain('handover');
  });
});

describe('roles', () => {
  it('knows managers', () => {
    expect(canManage(thread('idle'), owner)).toBe(true);
    expect(canManage(thread('idle'), admin)).toBe(true);
    expect(canManage(thread('idle'), other)).toBe(false);
  });

  it('reads the viewer role from the owner and the members', () => {
    const members: Thread['members'] = [
      { user_id: 'u-other', role: 'viewer', added_at: '2026-10-25T10:00:00Z' },
    ];
    expect(memberRole(thread('idle', { members }), owner)).toBe('owner');
    expect(memberRole(thread('idle', { members }), other)).toBe('viewer');
    expect(memberRole(thread('idle', { members }), admin)).toBeNull();
  });
});

describe('canParticipate', () => {
  const members: Thread['members'] = [
    { user_id: 'u-collab', role: 'collaborator', added_at: '2026-10-25T10:00:00Z' },
    { user_id: 'u-view', role: 'viewer', added_at: '2026-10-25T10:00:00Z' },
  ];
  const t = thread('running', { members });

  it('lets the owner and collaborators talk and decide', () => {
    expect(canParticipate(t, owner)).toBe(true);
    expect(canParticipate(t, { id: 'u-collab', role: 'member' })).toBe(true);
  });

  it('keeps viewers, nonmembers and nonmember administrators read-only', () => {
    expect(canParticipate(t, { id: 'u-view', role: 'member' })).toBe(false);
    expect(canParticipate(t, other)).toBe(false);
    expect(canParticipate(t, admin)).toBe(false);
  });
});

describe('what the Info panel lets the viewer change', () => {
  const thread = (status: ThreadStatus = 'running') =>
    ({
      owner_id: 'owner',
      members: [{ user_id: 'collab', role: 'collaborator', added_at: '' }],
      status,
    }) as unknown as Thread;
  const owner = { id: 'owner', role: 'member' };
  const collab = { id: 'collab', role: 'member' };

  it('lets collaborators edit context but not members, and nobody once it has ended', () => {
    expect(canEditContext(thread(), collab)).toBe(true);
    expect(canEditMembers(thread(), collab)).toBe(false);
    expect(canEditMembers(thread(), owner)).toBe(true);
    expect(canEditContext(thread('done'), owner)).toBe(false);
  });
});

describe('canContinueOnRunner (OV4e D6)', () => {
  const waiting = (reason: string | null, status: ThreadStatus = 'queued') =>
    ({ owner_id: 'owner', status, queue_reason: reason }) as unknown as Thread;
  const owner = { id: 'owner', role: 'member' };

  it.each(['runner_busy', 'runner_offline', 'runner_not_allowed', 'runner_unavailable'])(
    'offers the owner the way out of %s',
    (reason) => {
      expect(canContinueOnRunner(waiting(reason), owner)).toBe(true);
    },
  );

  it('does not offer it for capacity or seat reasons, no reason, or a thread that is not queued', () => {
    for (const reason of ['capacity', 'no_free_seat', 'pooled_acceptance_required', null])
      expect(canContinueOnRunner(waiting(reason), owner)).toBe(false);
    expect(canContinueOnRunner(waiting('runner_busy', 'running'), owner)).toBe(false);
  });

  it('is the owner only: not an administrator, a collaborator or anyone else', () => {
    expect(canContinueOnRunner(waiting('runner_busy'), { id: 'admin', role: 'admin' })).toBe(false);
    expect(canContinueOnRunner(waiting('runner_busy'), { id: 'other', role: 'member' })).toBe(
      false,
    );
  });
});
