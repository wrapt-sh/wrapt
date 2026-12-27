import { describe, expect, it } from 'vitest';
import { describeScopes, SCOPE_MODULES, validateTokenForm } from './scopes';

const valid = { name: 'CI', limited: false, scopes: new Set<string>(), days: '90' };

describe('validateTokenForm (ADR-0009)', () => {
  it('accepts a name of 1 to 100 characters and 1 to 365 days', () => {
    expect(validateTokenForm(valid)).toEqual({});
    expect(validateTokenForm({ ...valid, name: 'x'.repeat(100), days: '1' })).toEqual({});
    expect(validateTokenForm({ ...valid, days: '365' })).toEqual({});
  });

  it('rejects an empty or too long name', () => {
    expect(validateTokenForm({ ...valid, name: '   ' }).name).toBeDefined();
    expect(validateTokenForm({ ...valid, name: 'x'.repeat(101) }).name).toBeDefined();
  });

  it.each(['0', '366', '1.5', '', 'abc', '-3'])('rejects %j days', (days) => {
    expect(validateTokenForm({ ...valid, days }).days).toBeDefined();
  });

  it('needs a scope when limited, and none for the cli default', () => {
    expect(validateTokenForm({ ...valid, limited: true }).scopes).toBeDefined();
    expect(validateTokenForm({ ...valid, limited: true, scopes: new Set(['tasks:read']) })).toEqual(
      {},
    );
  });
});

describe('describeScopes', () => {
  it('collapses every module at read and write into "All modules"', () => {
    const all = SCOPE_MODULES.flatMap((m) => [`${m.id}:read`, `${m.id}:write`]);
    expect(describeScopes(all)).toEqual(['All modules']);
  });

  it('lists a partial set as is', () => {
    expect(describeScopes(['tasks:read', 'notes:write'])).toEqual(['tasks:read', 'notes:write']);
  });
});
