import { FUNNEL_LABEL } from './measure-model';
import {
  CAMPAIGN_TYPES,
  FUNNEL_STAGES,
  type CampaignType,
  type FunnelStageKey,
  type TemplateEditable,
  type TemplateInput,
  type TemplatePatch,
} from './types';

/*
 * The template editor's model (plan decision 8): the form text of a template and back, the
 * limits of CM7a's contract, and the words of its errors. The funnel emphasis is one stage of the
 * funnel (`FunnelStage.key`) or none (`null` in the contract, an empty string in the form).
 */

export const TEMPLATE_LIMITS = { label: 100, channels: 20, tasks: 30, item: 300 } as const;

/** The mockup's sections of the campaign page, offered as checkboxes. */
export const SECTION_CHOICES: readonly { value: string; label: string }[] = [
  { value: 'leads', label: 'Leads' },
  { value: 'work', label: 'Tasks and links' },
  { value: 'partners', label: 'Partners' },
  { value: 'readout', label: 'Readout' },
];

/** The form's text: lists are text (comma separated channels, one task per line). */
export interface TemplateDraft {
  label: string;
  channels: string;
  /** A funnel stage key; empty means no emphasis. */
  emphasis: string;
  /** A metric key such as `MET-3`; empty means no goal suggestion. */
  metric: string;
  tasks: string;
  sections: string[];
}

export const parseList = (text: string): string[] =>
  text
    .split(',')
    .map((s) => s.trim())
    .filter((s) => s !== '');

export const parseLines = (text: string): string[] =>
  text
    .split(/\r?\n/)
    .map((s) => s.trim())
    .filter((s) => s !== '');

/** A new custom template starts as the mockup's does. */
export const emptyDraft = (): TemplateDraft => ({
  label: 'New template',
  channels: '',
  emphasis: '',
  metric: '',
  tasks: 'Write the plan',
  sections: ['leads', 'work', 'readout'],
});

export const draftFromTemplate = (t: TemplateEditable): TemplateDraft => ({
  label: t.label,
  channels: t.channels.join(', '),
  emphasis: t.funnel_emphasis ?? '',
  metric: t.goal_suggestion?.metric_key ?? '',
  tasks: t.milestone_tasks.join('\n'),
  sections: [...t.sections],
});

const sameSet = (a: readonly string[], b: readonly string[]): boolean =>
  a.length === b.length && a.every((x) => b.includes(x));

/** The stage of a form value, or `null` for none (or a value that is not a stage). */
const emphasisOf = (value: string): FunnelStageKey | null =>
  FUNNEL_STAGES.find((stage) => stage === value) ?? null;

/** None, then the funnel stages in order with the funnel's own labels. */
export const emphasisOptions = (): { value: string; label: string }[] => [
  { value: '', label: 'None' },
  ...FUNNEL_STAGES.map((stage) => ({ value: stage, label: FUNNEL_LABEL[stage] })),
];

export function toInput(draft: TemplateDraft, type: CampaignType): Required<TemplateInput> {
  const metric = draft.metric.trim();
  return {
    type,
    label: draft.label.trim(),
    channels: parseList(draft.channels),
    funnel_emphasis: emphasisOf(draft.emphasis),
    goal_suggestion: metric === '' ? null : { metric_key: metric },
    milestone_tasks: parseLines(draft.tasks),
    sections: [...draft.sections],
  };
}

/** The fields that differ from the saved template (a merge patch; `type` never changes). */
export function toPatch(draft: TemplateDraft, t: TemplateEditable): TemplatePatch {
  const next = toInput(draft, t.type);
  const patch: TemplatePatch = {};
  if (next.label !== t.label) patch.label = next.label;
  if (next.channels.join('\n') !== t.channels.join('\n')) patch.channels = next.channels;
  if (next.funnel_emphasis !== t.funnel_emphasis) patch.funnel_emphasis = next.funnel_emphasis;
  if ((next.goal_suggestion?.metric_key ?? '') !== (t.goal_suggestion?.metric_key ?? ''))
    patch.goal_suggestion = next.goal_suggestion;
  if (next.milestone_tasks.join('\n') !== t.milestone_tasks.join('\n'))
    patch.milestone_tasks = next.milestone_tasks;
  if (!sameSet(next.sections, t.sections)) patch.sections = next.sections;
  return patch;
}

export const draftIsDirty = (draft: TemplateDraft, t: TemplateEditable): boolean =>
  Object.keys(toPatch(draft, t)).length > 0;

export interface DraftErrors {
  label?: string;
  channels?: string;
  tasks?: string;
}

/** The contract's limits, said before anything is sent. */
export function validateDraft(draft: TemplateDraft): DraftErrors {
  const errors: DraftErrors = {};
  const label = draft.label.trim();
  if (label === '' || label.length > TEMPLATE_LIMITS.label)
    errors.label = 'Give the template a label of 1 to 100 characters.';
  const channels = parseList(draft.channels);
  if (channels.length > TEMPLATE_LIMITS.channels) errors.channels = 'Use at most 20 channels.';
  else if (channels.some((c) => c.length > TEMPLATE_LIMITS.item))
    errors.channels = 'A channel is at most 300 characters.';
  const tasks = parseLines(draft.tasks);
  if (tasks.length > TEMPLATE_LIMITS.tasks) errors.tasks = 'Use at most 30 milestone tasks.';
  else if (tasks.some((t) => t.length > TEMPLATE_LIMITS.item))
    errors.tasks = 'A task title is at most 300 characters.';
  return errors;
}

export interface TemplateGroup {
  type: CampaignType;
  templates: TemplateEditable[];
}

/** By type in the campaign type order; the built-in first, then custom ones by label. */
export function groupTemplates(list: readonly TemplateEditable[]): TemplateGroup[] {
  return CAMPAIGN_TYPES.map((type) => ({
    type,
    templates: list
      .filter((t) => t.type === type)
      .sort((a, b) =>
        a.built_in === b.built_in ? a.label.localeCompare(b.label) : a.built_in ? -1 : 1,
      ),
  })).filter((g) => g.templates.length > 0);
}

/** The offered sections, plus any other one the template holds (kept, shown by its own text). */
export function sectionOptions(held: readonly string[]): { value: string; label: string }[] {
  const known = new Set(SECTION_CHOICES.map((s) => s.value));
  return [
    ...SECTION_CHOICES,
    ...held.filter((s) => !known.has(s)).map((s) => ({ value: s, label: s })),
  ];
}

const CODE_TEXT: Readonly<Record<string, string>> = {
  'campaigns.template_built_in': 'A built-in template can be edited but not deleted.',
  'campaigns.template_in_use':
    'Campaigns were already made from this template, so it cannot be deleted.',
  'campaigns.unknown_metric': 'That metric is not in the catalog.',
  'campaigns.not_admin': 'Only an admin can edit templates.',
};

export function templateErrorText(
  code: string | undefined,
  status: number,
  message: string,
): string {
  const known = code === undefined ? undefined : CODE_TEXT[code];
  if (known !== undefined) return known;
  if (status === 403) return 'Only an admin can edit templates.';
  return message;
}
