import { describe, expect, it } from 'vitest';
import { askRow } from './ask';

/* The palette's Ask provider (plan home-launchpad HL7, E14; ADR-0026 amendment; SHL-FR-16). */
describe('the Ask provider', () => {
  it('offers "Ask: <query>" for a non-empty query where Ask is available', () => {
    expect(askRow('  pricing test  ', true)).toEqual({
      id: 'ask',
      kind: 'ask',
      title: 'Ask: pricing test',
      subtitle: 'An answer with sources, from what you can open',
      shortcut: 'mod+j',
      question: 'pricing test',
    });
  });

  it('offers nothing for an empty query, or where Ask is not available', () => {
    expect(askRow('   ', true)).toBeUndefined();
    expect(askRow('pricing', false)).toBeUndefined();
  });
});
