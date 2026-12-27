import { describe, expect, it } from 'vitest';
import { stepSection } from './destinations';

describe('stepSection', () => {
  it('opens the AI accounts step at the seat pool section of Admin', () => {
    expect(stepSection('ai')).toBe('threads.pool');
  });

  it('opens the AI provider step at the seat pool too: Admin, Agents is gone (admin-menu-groups D3)', () => {
    expect(stepSection('provider')).toBe('threads.pool');
  });

  it('keeps the other steps at their sections', () => {
    expect(stepSection('sign_in')).toBe('signin');
    expect(stepSection('runner')).toBe('runners');
  });

  it('opens a step this build does not know at Admin, Instance', () => {
    expect(stepSection('later_step')).toBe('instance');
  });
});
