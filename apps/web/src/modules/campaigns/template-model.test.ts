import { describe, expect, it } from 'vitest';
import {
  draftFromTemplate,
  draftIsDirty,
  emptyDraft,
  groupTemplates,
  parseLines,
  parseList,
  emphasisOptions,
  sectionOptions,
  templateErrorText,
  toInput,
  toPatch,
  validateDraft,
  TEMPLATE_LIMITS,
} from './template-model';
import type { TemplateEditable } from './types';

const template = (over: Partial<TemplateEditable> = {}): TemplateEditable => ({
  id: 'tpl-launch',
  type: 'launch',
  label: 'Launch',
  channels: ['Blog', 'Email'],
  funnel_emphasis: null,
  goal_suggestion: { metric_key: 'MET-3', label: 'Signups', measurable: true },
  milestone_tasks: ['Brief', 'Announce'],
  sections: ['leads', 'work'],
  built_in: true,
  version: 3,
  updated_at: '2026-10-01T09:00:00Z',
  ...over,
});

describe('parseList and parseLines', () => {
  it('splits on commas, trims and drops blanks', () => {
    expect(parseList(' Email , LinkedIn,, ')).toEqual(['Email', 'LinkedIn']);
    expect(parseList('')).toEqual([]);
  });

  it('splits on lines, trims and drops blank lines', () => {
    expect(parseLines('Brief\n\n  Announce  \r\n')).toEqual(['Brief', 'Announce']);
  });
});

describe('drafts', () => {
  it('turns a template into form text and back into the same input', () => {
    const t = template();
    const draft = draftFromTemplate(t);
    expect(draft).toEqual({
      label: 'Launch',
      channels: 'Blog, Email',
      emphasis: '',
      metric: 'MET-3',
      tasks: 'Brief\nAnnounce',
      sections: ['leads', 'work'],
    });
    expect(toInput(draft, 'launch')).toEqual({
      type: 'launch',
      label: 'Launch',
      channels: ['Blog', 'Email'],
      funnel_emphasis: null,
      goal_suggestion: { metric_key: 'MET-3' },
      milestone_tasks: ['Brief', 'Announce'],
      sections: ['leads', 'work'],
    });
  });

  it('sends no goal suggestion when the metric is empty', () => {
    expect(toInput({ ...emptyDraft(), label: 'X' }, 'other').goal_suggestion).toBeNull();
  });

  it('starts a new draft with the mockup defaults', () => {
    expect(emptyDraft()).toEqual({
      label: 'New template',
      channels: '',
      emphasis: '',
      metric: '',
      tasks: 'Write the plan',
      sections: ['leads', 'work', 'readout'],
    });
  });

  it('reads the funnel emphasis of a template and sends it back, none as null', () => {
    const t = template({ funnel_emphasis: 'leads' });
    const draft = draftFromTemplate(t);
    expect(draft.emphasis).toBe('leads');
    expect(toInput(draft, 'launch').funnel_emphasis).toBe('leads');
    expect(toInput({ ...draft, emphasis: '' }, 'launch').funnel_emphasis).toBeNull();
    expect(draftFromTemplate(template({ funnel_emphasis: null })).emphasis).toBe('');
  });

  it('tells a changed draft from an untouched one', () => {
    const t = template();
    expect(draftIsDirty(draftFromTemplate(t), t)).toBe(false);
    expect(draftIsDirty({ ...draftFromTemplate(t), label: 'Launch 2' }, t)).toBe(true);
    expect(draftIsDirty({ ...draftFromTemplate(t), sections: ['work', 'leads'] }, t)).toBe(false);
  });

  it('builds a patch of the changed fields only', () => {
    const t = template();
    const draft = { ...draftFromTemplate(t), label: 'Launch 2', metric: '' };
    expect(toPatch(draft, t)).toEqual({ label: 'Launch 2', goal_suggestion: null });
    expect(toPatch(draftFromTemplate(t), t)).toEqual({});
  });

  it('patches the emphasis when it is set, changed or cleared', () => {
    const t = template();
    expect(toPatch({ ...draftFromTemplate(t), emphasis: 'won' }, t)).toEqual({
      funnel_emphasis: 'won',
    });
    const emphasised = template({ funnel_emphasis: 'leads' });
    expect(toPatch({ ...draftFromTemplate(emphasised), emphasis: '' }, emphasised)).toEqual({
      funnel_emphasis: null,
    });
    expect(draftIsDirty({ ...draftFromTemplate(t), emphasis: 'won' }, t)).toBe(true);
  });
});

describe('validateDraft', () => {
  const ok = draftFromTemplate(template());

  it('accepts a good draft', () => {
    expect(validateDraft(ok)).toEqual({});
  });

  it('needs a label of 1 to 100 characters', () => {
    expect(validateDraft({ ...ok, label: '  ' }).label).toBeDefined();
    expect(validateDraft({ ...ok, label: 'x'.repeat(101) }).label).toBeDefined();
    expect(validateDraft({ ...ok, label: 'x'.repeat(100) }).label).toBeUndefined();
  });

  it('allows at most 20 channels and 30 milestone tasks', () => {
    const many = (n: number) => Array.from({ length: n }, (_, i) => `c${String(i)}`);
    expect(validateDraft({ ...ok, channels: many(TEMPLATE_LIMITS.channels).join(',') })).toEqual(
      {},
    );
    expect(
      validateDraft({ ...ok, channels: many(TEMPLATE_LIMITS.channels + 1).join(',') }).channels,
    ).toMatch(/at most 20/);
    expect(
      validateDraft({ ...ok, tasks: many(TEMPLATE_LIMITS.tasks + 1).join('\n') }).tasks,
    ).toMatch(/at most 30/);
  });

  it('refuses an item longer than 300 characters', () => {
    expect(validateDraft({ ...ok, tasks: 'y'.repeat(301) }).tasks).toMatch(/300/);
    expect(validateDraft({ ...ok, channels: 'y'.repeat(301) }).channels).toMatch(/300/);
  });
});

describe('groupTemplates', () => {
  it('orders by type, built-in first then custom by label', () => {
    const list = [
      template({ id: 'c2', type: 'webinar', label: 'Zeta', built_in: false }),
      template({ id: 'w', type: 'webinar', label: 'Webinar' }),
      template({ id: 'l', type: 'launch', label: 'Launch' }),
      template({ id: 'c1', type: 'webinar', label: 'Alpha', built_in: false }),
    ];
    const groups = groupTemplates(list);
    expect(groups.map((g) => g.type)).toEqual(['webinar', 'launch']);
    expect(groups[0]?.templates.map((t) => t.id)).toEqual(['w', 'c1', 'c2']);
  });
});

describe('sectionOptions', () => {
  it('offers the four sections and keeps any other one the template holds', () => {
    const options = sectionOptions(['leads', 'Overview']);
    expect(options.map((o) => o.value)).toEqual([
      'leads',
      'work',
      'partners',
      'readout',
      'Overview',
    ]);
    expect(options.find((o) => o.value === 'work')?.label).toBe('Tasks and links');
    expect(options.find((o) => o.value === 'Overview')?.label).toBe('Overview');
  });
});

describe('emphasisOptions', () => {
  it('offers none first, then the seven funnel stages by their labels', () => {
    const options = emphasisOptions();
    expect(options.map((o) => o.value)).toEqual([
      '',
      'spend',
      'reach',
      'engagement',
      'leads',
      'qualified',
      'pipeline',
      'won',
    ]);
    expect(options[0]?.label).toBe('None');
    expect(options.find((o) => o.value === 'qualified')?.label).toBe('Qualified (deal created)');
  });
});

describe('templateErrorText', () => {
  it('words the template codes and falls back to the message', () => {
    expect(templateErrorText('campaigns.template_built_in', 409, 'x')).toMatch(/built-in/);
    expect(templateErrorText('campaigns.template_in_use', 409, 'x')).toMatch(/already made/);
    expect(templateErrorText('campaigns.unknown_metric', 422, 'x')).toBe(
      'That metric is not in the catalog.',
    );
    expect(templateErrorText(undefined, 403, 'x')).toMatch(/admin/);
    expect(templateErrorText(undefined, 500, 'Boom')).toBe('Boom');
  });
});
