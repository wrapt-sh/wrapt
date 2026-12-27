import { describe, expect, it, vi } from 'vitest';
import { mockBootstrap } from '@/shell/mocks/user';
import { createOnboardingGate, onboardingStateOf } from './state';

describe('onboarding gate', () => {
  it.each([
    ['pending', true],
    ['done', false],
    ['not_required', false],
    [undefined, false],
  ] as const)('state %s is pending: %s', (state, pending) => {
    expect(createOnboardingGate(state).isPending()).toBe(pending);
  });

  it('is cleared by complete and tells its subscribers once', () => {
    const gate = createOnboardingGate('pending');
    const listener = vi.fn();
    const stop = gate.subscribe(listener);
    gate.complete();
    gate.complete();
    expect(gate.isPending()).toBe(false);
    expect(listener).toHaveBeenCalledTimes(1);
    stop();
  });

  it('stops telling a subscriber that unsubscribed', () => {
    const gate = createOnboardingGate('pending');
    const listener = vi.fn();
    gate.subscribe(listener)();
    gate.complete();
    expect(listener).not.toHaveBeenCalled();
  });

  it('reads the state from the bootstrap', () => {
    expect(onboardingStateOf(mockBootstrap)).toBe('done');
    expect(onboardingStateOf({ ...mockBootstrap, onboarding: { state: 'pending' } } as never)).toBe(
      'pending',
    );
  });
});
