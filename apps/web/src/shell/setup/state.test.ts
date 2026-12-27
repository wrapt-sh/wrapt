import { describe, expect, it } from 'vitest';
import { mockBootstrap } from '@/shell/mocks/user';
import { createSetupGate, isSetupPath, setupPendingOf } from './state';

describe('setup state', () => {
  it('knows the setup path with or without a trailing slash', () => {
    expect(isSetupPath('/setup')).toBe(true);
    expect(isSetupPath('/setup/')).toBe(true);
    expect(isSetupPath('/setup/x')).toBe(false);
    expect(isSetupPath('/welcome')).toBe(false);
  });

  it('reads setup_pending from the bootstrap: only a literal true counts', () => {
    expect(setupPendingOf({ ...mockBootstrap, setup_pending: true })).toBe(true);
    expect(setupPendingOf({ ...mockBootstrap, setup_pending: false })).toBe(false);
    expect(setupPendingOf({ ...mockBootstrap, setup_pending: null })).toBe(false);
    expect(setupPendingOf(mockBootstrap)).toBe(false);
  });

  it('the gate is pending until setup is completed', () => {
    const gate = createSetupGate(true);
    expect(gate.isPending()).toBe(true);
    gate.complete();
    expect(gate.isPending()).toBe(false);
    expect(createSetupGate(false).isPending()).toBe(false);
  });
});
