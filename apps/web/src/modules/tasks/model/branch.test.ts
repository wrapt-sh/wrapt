import { describe, expect, it } from 'vitest';
import { branchName } from './branch';
describe('branch names (A4)', () => {
  it('uses a lower-case key and an ASCII slug with a total limit of 60 characters', () => {
    expect(branchName('T-205', 'Fix checkout total')).toBe('t-205/fix-checkout-total');
    expect(branchName('T-205', 'Réparer — checkout / total!')).toBe('t-205/reparer-checkout-total');
    const long = branchName('T-205', 'Very long title '.repeat(20));
    expect(long.length).toBeLessThanOrEqual(60);
    expect(long).toMatch(/^t-205\/[a-z0-9]+(?:-[a-z0-9]+)*$/);
    expect(branchName('T-205', '🔧')).toBe('t-205/task');
  });
});
