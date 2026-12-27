import { describe, expect, it } from 'vitest';
import { NOTE_TEMPLATES, STARTER_TEMPLATES } from './templates';

const TYPES = ['p', 'h1', 'h2', 'h3', 'li', 'ol', 'todo', 'quote', 'callout', 'hr'];

describe('page templates (NTS-FR-60)', () => {
  it('has the seven templates with the PRD names', () => {
    expect(NOTE_TEMPLATES.map((t) => t.name)).toEqual([
      'Spec',
      'Design doc',
      'Meeting agenda',
      'Decision record',
      'Experiment readout',
      'Customer pilot plan',
      'Postmortem',
    ]);
    expect(STARTER_TEMPLATES.map((t) => t.name)).toEqual([
      'Spec',
      'Design doc',
      'Meeting agenda',
      'Decision record',
    ]);
  });

  it('uses valid block types and starts with a heading', () => {
    for (const template of NOTE_TEMPLATES) {
      expect(template.blocks[0]?.type).toBe('h2');
      for (const block of template.blocks) expect(TYPES).toContain(block.type);
    }
  });

  it('keeps the mockup contents of Spec', () => {
    expect(NOTE_TEMPLATES[0]?.blocks).toEqual([
      { type: 'h2', text: 'Problem' },
      { type: 'p' },
      { type: 'h2', text: 'Goals' },
      { type: 'li' },
      { type: 'h2', text: 'Non-goals' },
      { type: 'li' },
      { type: 'h2', text: 'Proposal' },
      { type: 'p' },
      { type: 'h2', text: 'Open questions' },
      { type: 'todo' },
    ]);
  });
});
