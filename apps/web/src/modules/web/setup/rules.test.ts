import { describe, expect, it } from 'vitest';
import { ASK_ALL, BY_REGION, answerOf } from './rules';

describe('the rules a policy stands for', () => {
  it('knows the two that the setup offers', () => {
    expect(answerOf(BY_REGION)).toBe('region');
    expect(answerOf(ASK_ALL)).toBe('all');
    // However it is written: nobody is measured before they agree.
    expect(answerOf({ default_mode: 'consent_required', modes: { FR: 'consent_required' } })).toBe(
      'all',
    );
  });

  it('calls everything else own rules', () => {
    expect(answerOf({ default_mode: 'full', modes: {} })).toBe('own');
    expect(answerOf({ default_mode: 'full', modes: { EEA: 'consent_required' } })).toBe('own');
    expect(answerOf({ ...BY_REGION, modes: { ...BY_REGION.modes, US: 'full' } })).toBe('own');
  });
});
