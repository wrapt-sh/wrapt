import { describe, expect, it } from 'vitest';
import { canManage, canResume, canTest, loopActions, type Viewer } from './permissions';

const maya: Viewer = { id: 'u-maya', role: 'admin' };
const tom: Viewer = { id: 'u-tom', role: 'member' };
const gwen: Viewer = { id: 'u-gwen', role: 'guest' };

const loop = (over: Record<string, unknown> = {}) => ({
  owner_id: 'u-tom',
  status: 'active' as const,
  paused: null as {
    cause: 'manual' | 'auto_failures' | 'permission_revoked' | 'frozen' | 'moving';
  } | null,
  ...over,
});

describe('canManage / canTest (D5)', () => {
  it('lets the owner and admins manage', () => {
    expect(canManage(loop(), tom)).toBe(true);
    expect(canManage(loop(), maya)).toBe(true);
    expect(canManage(loop({ owner_id: 'u-maya' }), tom)).toBe(false);
    expect(canManage(loop(), gwen)).toBe(false);
  });

  it('lets any member test, not a guest', () => {
    expect(canTest(loop({ owner_id: 'u-maya' }), tom)).toBe(true);
    expect(canTest(loop(), maya)).toBe(true);
    expect(canTest(loop(), gwen)).toBe(false);
  });

  it('keeps a frozen loop paused for non-admins', () => {
    const frozen = loop({ status: 'paused', paused: { cause: 'frozen' } });
    expect(canResume(frozen, tom)).toBe(false);
    expect(canResume(frozen, maya)).toBe(true);
    const moving = loop({ status: 'paused', paused: { cause: 'moving' } });
    expect(canResume(moving, tom)).toBe(false);
    expect(canResume(moving, maya)).toBe(true);
    const manual = loop({ status: 'paused', paused: { cause: 'manual' } });
    expect(canResume(manual, tom)).toBe(true);
    expect(canResume(manual, { id: 'u-x', role: 'member' })).toBe(false);
  });
});

describe('loopActions (D7)', () => {
  it('active, owner: Run now primary, Test, Pause, overflow', () => {
    const a = loopActions(loop(), tom);
    expect(a.runNow).toMatchObject({ visible: true, disabled: false, primary: true });
    expect(a.test).toMatchObject({ visible: true, disabled: false, primary: false });
    expect(a.pause).toMatchObject({ visible: true, disabled: false });
    expect(a.resume.visible).toBe(false);
    expect(a.publish.visible).toBe(false);
    expect(a.edit.visible).toBe(true);
    expect(a.archive.visible).toBe(true);
    expect(a.versions.visible).toBe(true);
    expect(a.duplicate.visible).toBe(true);
  });

  it('active, other member: only Test, Versions and Duplicate', () => {
    const a = loopActions(loop({ owner_id: 'u-maya' }), tom);
    expect(a.runNow.visible).toBe(false);
    expect(a.pause.visible).toBe(false);
    expect(a.edit.visible).toBe(false);
    expect(a.archive.visible).toBe(false);
    expect(a.test).toMatchObject({ visible: true, disabled: false });
    expect(a.versions.visible).toBe(true);
    expect(a.duplicate.visible).toBe(true);
  });

  it('disables Run now while a run is active, with a reason', () => {
    const a = loopActions(loop(), tom, { runActive: true });
    expect(a.runNow).toMatchObject({ visible: true, disabled: true });
    expect(a.runNow.reason).toBe('A run of this loop is already in progress');
  });

  it('paused: Run now enabled for the owner, Resume shown; frozen blocks both for non-admins', () => {
    const paused = loop({ status: 'paused', paused: { cause: 'manual' } });
    const a = loopActions(paused, tom);
    expect(a.runNow).toMatchObject({ visible: true, disabled: false });
    expect(a.resume).toMatchObject({ visible: true, disabled: false });
    expect(a.pause.visible).toBe(false);

    const frozen = loop({ status: 'paused', paused: { cause: 'frozen' } });
    const f = loopActions(frozen, tom);
    expect(f.runNow).toMatchObject({ visible: true, disabled: true });
    expect(f.runNow.reason).toBe('Frozen by an admin');
    expect(f.resume).toMatchObject({ visible: true, disabled: true });
    const fa = loopActions(frozen, maya);
    expect(fa.resume).toMatchObject({ visible: true, disabled: false });
    expect(fa.runNow.disabled).toBe(true);
  });

  it('draft: Test primary and Publish; no Run now, Pause or Resume', () => {
    const a = loopActions(loop({ status: 'draft' }), tom);
    expect(a.test).toMatchObject({ visible: true, primary: true });
    expect(a.publish).toMatchObject({ visible: true, disabled: false });
    expect(a.runNow.visible).toBe(false);
    expect(a.pause.visible).toBe(false);
    expect(a.resume.visible).toBe(false);
  });

  it('an unavailable loop disables Run now, Test and Publish with the reason as their tooltip', () => {
    const reason = 'Not available yet: it needs the Acme integration.';
    const a = loopActions(loop({ status: 'draft' }), tom, { unavailable: reason });
    for (const action of [a.test, a.publish]) {
      expect(action).toMatchObject({ visible: true, disabled: true, reason });
    }
    const active = loopActions(loop(), tom, { unavailable: reason });
    expect(active.runNow).toMatchObject({ disabled: true, reason });
    expect(active.test).toMatchObject({ disabled: true, reason });
    expect(active.pause.disabled).toBe(false);
  });

  it('an archived loop offers nothing to change', () => {
    const a = loopActions(loop({ status: 'archived' }), maya);
    for (const key of [
      'runNow',
      'test',
      'pause',
      'resume',
      'publish',
      'edit',
      'archive',
    ] as const) {
      expect(a[key].visible).toBe(false);
    }
  });

  it('a guest sees no actions but Versions', () => {
    const a = loopActions(loop(), gwen);
    expect(a.runNow.visible).toBe(false);
    expect(a.test.visible).toBe(false);
    expect(a.duplicate.visible).toBe(false);
    expect(a.versions.visible).toBe(true);
  });
});
