import { expect, it } from 'vitest';
import { asksFirst } from './property';

it('says whether anybody is asked before they are measured', () => {
  expect(asksFirst({ default_mode: 'consent_required', modes: {} })).toBe(true);
  expect(asksFirst({ default_mode: 'full', modes: { EEA: 'consent_required' } })).toBe(true);
  expect(asksFirst({ default_mode: 'full', modes: { FR: 'exempt_measurement' } })).toBe(false);
});
