import type { TemplateBlock } from '@wrapt/editor';

/**
 * The page templates of NTS-FR-60 (UI5 D10). The first four are the mockup's `NOTE_TEMPLATES`;
 * the others follow the same style. Empty blocks are the writing slots under each heading.
 */
export interface NoteTemplate {
  name: string;
  blocks: readonly TemplateBlock[];
}

const h = (text: string): TemplateBlock => ({ type: 'h2', text });
const p: TemplateBlock = { type: 'p' };
const li: TemplateBlock = { type: 'li' };
const todo: TemplateBlock = { type: 'todo' };

export const NOTE_TEMPLATES: readonly NoteTemplate[] = [
  {
    name: 'Spec',
    blocks: [
      h('Problem'),
      p,
      h('Goals'),
      li,
      h('Non-goals'),
      li,
      h('Proposal'),
      p,
      h('Open questions'),
      todo,
    ],
  },
  {
    name: 'Design doc',
    blocks: [h('Context'), p, h('Decision'), p, h('Alternatives'), li, h('Consequences'), p],
  },
  {
    name: 'Meeting agenda',
    blocks: [h('Agenda'), todo, h('Notes'), p, h('Action items'), todo],
  },
  {
    name: 'Decision record',
    blocks: [h('Decision'), p, h('Why'), p, h('Options considered'), li],
  },
  {
    name: 'Experiment readout',
    blocks: [
      h('Hypothesis'),
      p,
      h('Setup'),
      p,
      h('Results'),
      li,
      h('Decision'),
      p,
      h('Follow-ups'),
      todo,
    ],
  },
  {
    name: 'Customer pilot plan',
    blocks: [
      h('Goals'),
      li,
      h('Scope'),
      p,
      h('Success criteria'),
      li,
      h('Timeline'),
      p,
      h('Risks'),
      li,
      h('Next steps'),
      todo,
    ],
  },
  {
    name: 'Postmortem',
    blocks: [
      h('Summary'),
      p,
      h('Impact'),
      p,
      h('Timeline'),
      li,
      h('Root cause'),
      p,
      h('What went well'),
      li,
      h('What to improve'),
      li,
      h('Action items'),
      todo,
    ],
  },
];

/** The chips shown inline; the rest sit behind "All templates". */
export const STARTER_TEMPLATES = NOTE_TEMPLATES.slice(0, 4);
