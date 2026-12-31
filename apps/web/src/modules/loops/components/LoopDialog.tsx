import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import {
  Button,
  Checkbox,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Input,
  Pill,
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
  Textarea,
} from '@wrapt/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { Repeat } from 'lucide-react';
import { useEffect, useId, useMemo, useRef, useState } from 'react';
import {
  auxQueryOptions,
  currentProjectSlug,
  guardedMutationFn,
  moduleRequest,
  useCurrentUser,
  usePluginEnabled,
  useWriteState,
} from '@/shell/sdk';
import {
  createBody,
  cronOf,
  editedDefinition,
  mergeEdits,
  emptyState,
  eventTypesOf,
  fieldOf,
  NAME_MAX,
  POLICIES,
  PRESETS,
  companyWrites,
  isPluginWrite,
  keepsUnavailable,
  pluginFieldVisible,
  pluginPicker,
  stateFromDefinition,
  withCustom,
  withPluginTool,
  withoutPluginRef,
  withPrompt,
  withTemplate,
  writeTools,
  type DialogState,
  type ScheduleChoice,
} from '../dialog-model';
import {
  fmtWhen,
  policySentence,
  reasonSentence,
  toolName,
  unavailableText,
  viewerTimeZone,
} from '../format';
import { invalidateLoopDefinitions } from '../invalidation';
import {
  createLoop,
  loopEntityQuery,
  pluginToolsQuery,
  saveDraft,
  schedulePreviewQuery,
  templatesQuery,
  updateLoop,
} from '../requests';
import type { LoopDefinition, LoopEntity, TemplateInfo, UpdateLoopBody } from '../types';
import { Chip, Field, GroupField, OptionCard, Segmented } from './DialogParts';

export type LoopDialogMode = 'new' | 'edit' | 'duplicate';

export interface LoopDialogProps {
  mode: LoopDialogMode;
  /** The loop an `edit` changes or a `duplicate` copies; absent for `new`. */
  loop?: LoopEntity | undefined;
  /** A template to preselect (`?template=`). */
  template?: string | undefined;
  /**
   * Instructions to open a `new` loop with: they become the instructions, and the first non-empty
   * line (trimmed, cut to the name's limit) becomes the name. Blank text changes nothing; `edit`
   * and `duplicate` ignore it. When `template` is given too, the prompt wins over the template's
   * instructions and name (the template's other fields still apply).
   */
  initialPrompt?: string | undefined;
  onClose: () => void;
}

const TITLES: Record<LoopDialogMode, string> = {
  new: 'New loop',
  edit: 'Edit loop',
  duplicate: 'Duplicate loop',
};

const SUBMIT: Record<LoopDialogMode, string> = {
  new: 'Create loop',
  edit: 'Save draft',
  duplicate: 'Create loop',
};

const INPUT_LABELS: Record<string, string> = {
  space: 'Notes space',
  parent: 'Parent page (optional)',
  period_days: 'Period in days',
};
const inputLabel = (name: string, required: boolean): string =>
  INPUT_LABELS[name] ??
  `${name.charAt(0).toUpperCase()}${name.slice(1).replaceAll('_', ' ')}${required ? '' : ' (optional)'}`;

const SCHEDULE_ITEMS: { value: ScheduleChoice; label: string }[] = [
  ...PRESETS.map((p) => ({ value: p.id, label: p.label })),
  { value: 'custom', label: 'Custom schedule…' },
  { value: 'manual', label: 'Only when started' },
];

const EVENT_ITEM: { value: ScheduleChoice; label: string } = {
  value: 'event',
  label: 'When something happens',
};

const KINDS = [
  { value: 'agent', label: 'Agent, no machine' },
  { value: 'sandbox', label: 'VM' },
] as const;
const AGENTS = [
  { value: 'claude', label: 'Claude Code' },
  { value: 'codex', label: 'Codex' },
] as const;
const POLICY_ITEMS = POLICIES.map((p) => ({ value: p.id, label: p.label }));
const TASK_ITEMS = [
  { value: 'suggest', label: 'Suggest tasks' },
  { value: 'create', label: 'Create tasks' },
];

const cronProblem = (cron: string): string | undefined =>
  cron.trim().split(/\s+/).length === 5
    ? undefined
    : 'Use a 5-field cron pattern, for example 0 9 * * 1-5.';

interface SpaceList {
  items: { id: string; name: string; archived_at?: string | null }[];
}

/** The viewer's Notes spaces, for a template's `space` input (Notes' own endpoint). */
const spacesQuery = () => {
  const project = currentProjectSlug();
  return auxQueryOptions<SpaceList>({
    module: 'loops',
    name: 'notes-spaces',
    ...(project === undefined ? {} : { params: { project } }),
    fetch: (signal) =>
      moduleRequest<SpaceList>('GET', '/api/v1/notes/spaces', {
        ...(project === undefined ? {} : { query: { project } }),
        signal,
      }),
  });
};

const NO_PROJECT = '__none__';

/** The projects the viewer may start a thread in (Threads' own endpoint, as the spaces above). */
const projectOptionsQuery = () =>
  auxQueryOptions<{ projects: { id: string; name: string }[] }>({
    module: 'loops',
    name: 'thread-projects',
    fetch: (signal) =>
      moduleRequest<{ projects: { id: string; name: string }[] }>(
        'GET',
        '/api/v1/threads/options',
        {
          signal,
        },
      ),
  });

const zoneChoices = (current: string): { value: string; label: string }[] => {
  const supported =
    (Intl as { supportedValuesOf?: (key: string) => string[] }).supportedValuesOf?.('timeZone') ??
    [];
  return [...new Set<string>(['UTC', viewerTimeZone(), current, ...supported])].map((z) => ({
    value: z,
    label: z,
  }));
};

/** The definition an edit starts from: the draft's, else the current version's. */
const definitionOf = (entity: LoopEntity): LoopDefinition | undefined =>
  (entity.detail.draft ?? entity.detail.current)?.definition;

const toggle = (list: string[], id: string): string[] =>
  list.includes(id) ? list.filter((x) => x !== id) : [...list, id];

/**
 * The loop dialog (AG7b D11): *New*, *Edit* and *Duplicate* in one component, in the mockup's
 * order: Start from, Name, Runs, Instructions, then the two columns. A template fixes the class,
 * reads, writes and results, so those are shown read-only; a custom loop edits them.
 */
export default function LoopDialog({
  mode,
  loop,
  template: initialTemplate,
  initialPrompt,
  onClose,
}: LoopDialogProps) {
  const me = useCurrentUser();
  const isAdmin = me.role === 'admin';
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const write = useWriteState();
  const ids = useId();

  const templates = useQuery(templatesQuery());
  const items = templates.data?.items;
  const notesEnabled = usePluginEnabled('notes');

  // The loop as the edit started: its version and values stay until the person resolves a conflict.
  const [origin, setOrigin] = useState<LoopEntity | undefined>(loop);
  const rebase = useRef<LoopEntity | null>(null);
  const baseDefinition = loop === undefined ? undefined : definitionOf(loop);
  const [state, setState] = useState<DialogState>(() =>
    loop && baseDefinition
      ? stateFromDefinition(
          baseDefinition,
          mode === 'duplicate' ? `Copy of ${loop.name}` : loop.name,
          mode === 'edit' ? loop.task_ref : null,
          viewerTimeZone(),
        )
      : withPrompt(emptyState(viewerTimeZone()), mode === 'new' ? initialPrompt : undefined),
  );
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [pending, setPending] = useState(false);
  const [conflict, setConflict] = useState<{ name: string; instructions: string } | null>(null);
  const attempt = useRef<{ fingerprint: string; key: string } | null>(null);
  const nameField = useRef<HTMLInputElement>(null);
  const cronField = useRef<HTMLInputElement>(null);

  const set = (patch: Partial<DialogState>): void => {
    setState((s) => ({ ...s, ...patch }));
  };
  const clearError = (field: string): void => {
    setErrors((e) =>
      field in e ? Object.fromEntries(Object.entries(e).filter(([k]) => k !== field)) : e,
    );
  };

  // `?template=` preselects once the templates are known.
  const [seeded, setSeeded] = useState(false);
  if (!seeded && items) {
    setSeeded(true);
    const found =
      mode === 'new' ? items.find((t) => t.id === initialTemplate && t.available) : undefined;
    if (found) {
      setState((s) => withPrompt(withTemplate(s, found), initialPrompt));
    }
  }

  const template: TemplateInfo | undefined = items?.find((t) => t.id === state.template);
  // The spaces are Notes' own: asked for only by a template with a `space` input, and not at all
  // while Notes is not enabled (PL7 Notes).
  const spaces = useQuery({
    ...spacesQuery(),
    enabled: notesEnabled && (template?.inputs.some((i) => i.name === 'space') ?? false),
  });
  const isTemplate = state.template !== null;
  // The tools of the enabled service plugins (PL8-4): asked for by a custom loop of its own.
  const pluginTools = useQuery({
    ...pluginToolsQuery(),
    enabled: !isTemplate,
  });
  const catalog = pluginTools.data;
  const picker = pluginPicker(state, catalog);
  const cron = cronOf(state);
  // A loop that starts on an event keeps that choice in the list; the dialog does not create one.
  const scheduleItems =
    state.schedule === 'event' ? [...SCHEDULE_ITEMS, EVENT_ITEM] : SCHEDULE_ITEMS;
  const eventTypes = eventTypesOf(state);
  const customCronProblem = state.schedule === 'custom' ? cronProblem(state.cron) : undefined;

  // The next five fires of the schedule (FR-10), a moment after the person stops typing.
  const wanted = cron !== null && cronProblem(cron) === undefined ? cron : null;
  const [previewCron, setPreviewCron] = useState<string | null>(wanted);
  useEffect(() => {
    if (wanted === previewCron) return;
    const timer = setTimeout(() => {
      setPreviewCron(wanted);
    }, 250);
    return () => {
      clearTimeout(timer);
    };
  }, [wanted, previewCron]);
  const preview = useQuery({
    ...schedulePreviewQuery(previewCron ?? '', state.timezone),
    enabled: previewCron !== null,
    retry: false,
  });
  const previewError = preview.isError
    ? (toApiError(preview.error).problem?.errors?.[0]?.message ?? 'This schedule is not valid.')
    : undefined;
  const cronMessage =
    state.schedule === 'custom'
      ? (customCronProblem ?? errors['schedule'] ?? previewError)
      : undefined;

  const projects = useQuery(projectOptionsQuery());
  const tasksEnabled = usePluginEnabled('tasks');
  const projectItems = useMemo(() => {
    const live = (projects.data?.projects ?? []).map((p) => ({ value: p.id, label: p.name }));
    // A stored project that is not in the list (archived since) keeps its place in the select.
    const known =
      state.project === '' ||
      projects.data === undefined ||
      live.some((p) => p.value === state.project);
    return [
      { value: NO_PROJECT, label: 'No project' },
      ...live,
      ...(known ? [] : [{ value: state.project, label: 'Archived project' }]),
    ];
  }, [projects.data, state.project]);
  const writeChoices = useMemo(() => {
    const offered = writeTools({ notes: notesEnabled, tasks: tasksEnabled });
    const known = offered.map((s) => s.id);
    return [
      ...offered,
      ...companyWrites(state, catalog)
        .filter((w) => !known.includes(w))
        .map((w) => ({ id: w, label: toolName(w) })),
    ];
  }, [state, catalog, notesEnabled, tasksEnabled]);
  const timezoneItems = useMemo(() => zoneChoices(state.timezone), [state.timezone]);

  const validate = (): boolean => {
    const next: Record<string, string> = {};
    if (state.name.trim() === '') next['name'] = 'Name the loop to create it';
    if (state.schedule === 'custom' && state.keptTriggers === null) {
      if (state.cron.trim() === '') next['schedule'] = 'Enter a cron pattern';
      else if (customCronProblem) next['schedule'] = customCronProblem;
    }
    if (template) {
      for (const input of template.inputs) {
        if (input.required && (state.inputs[input.name] ?? '').trim() === '') {
          next[`input:${input.name}`] =
            input.name === 'space'
              ? 'Choose the space for the digest note'
              : `Fill in ${inputLabel(input.name, true).toLowerCase()}`;
        }
      }
    } else if (state.policy === 'direct_above') {
      const n = Number(state.threshold);
      if (!Number.isFinite(n) || n < 1 || n > 100)
        next['output'] = 'Use a percentage from 1 to 100';
    }
    setErrors(next);
    if (next['name']) nameField.current?.focus();
    else if (next['schedule']) cronField.current?.focus();
    return Object.keys(next).length === 0;
  };

  /** The loop as the cache has it now; a conflict refreshes it. */
  const latest = (): LoopEntity | undefined =>
    loop === undefined
      ? undefined
      : queryClient.getQueryData<LoopEntity>(loopEntityQuery(loop.key).queryKey);

  const applyProblem = (error: unknown): void => {
    const api = toApiError(error);
    const next: Record<string, string> = {};
    for (const e of api.problem?.errors ?? []) {
      const field = fieldOf(e.pointer ?? '', (i) => {
        const id = state.writes[i];
        return id !== undefined && isPluginWrite(id, catalog);
      });
      next[field] ??= e.message ?? 'This is not valid';
    }
    if (Object.keys(next).length === 0) {
      const reason = (api.problem as { reason?: unknown } | undefined)?.reason;
      const detail = api.problem?.detail;
      next['form'] =
        reasonSentence(typeof reason === 'string' ? reason : undefined, detail) ??
        detail ??
        'Could not save the loop. Try again in a moment.';
    }
    setErrors(next);
  };

  /**
   * Saves what the person changed against what the edit started from (ADR-0021): the
   * `If-Match` is the version of that start, so a loop that moved since answers 412. Only after the
   * person picks *Keep mine* does the edit rebase onto the newer loop (`rebase`).
   */
  async function saveEdit(): Promise<void> {
    if (!origin) throw new Error('The loop to edit is missing');
    const target = rebase.current ?? origin;
    const originDef = definitionOf(origin);
    const targetDef = definitionOf(target) ?? originDef;
    if (!originDef || !targetDef) throw new Error('The loop has no definition to edit');
    const { definition, changed } = mergeEdits(
      originDef,
      editedDefinition(originDef, state, template),
      targetDef,
    );
    let version = target.version;
    await guardedMutationFn(async () => {
      const patch: UpdateLoopBody = {};
      if (state.name.trim() !== origin.name) patch.name = state.name.trim();
      const task = state.taskRef.trim();
      if (task !== (origin.task_ref ?? '')) patch.task_ref = task === '' ? null : task;
      if (Object.keys(patch).length > 0) {
        const updated = await updateLoop(origin.key, patch, version);
        version = updated.version;
      }
      if (changed) {
        await saveDraft(
          origin.key,
          definition,
          version,
          newIdempotencyKey(),
          keepsUnavailable(state, catalog),
        );
      }
    })(undefined);
    await invalidateLoopDefinitions(origin.key);
    onClose();
  }

  async function submit(): Promise<void> {
    if (pending || !validate()) return;
    setPending(true);
    setConflict(null);
    try {
      if (mode === 'edit' && loop) {
        await saveEdit();
      } else {
        const body = createBody(state, template, keepsUnavailable(state, catalog));
        const fingerprint = JSON.stringify(body);
        if (attempt.current?.fingerprint !== fingerprint) {
          attempt.current = { fingerprint, key: newIdempotencyKey() };
        }
        const key = attempt.current.key;
        const created = await guardedMutationFn(() => createLoop(body, key))(undefined);
        await invalidateLoopDefinitions(created.loop.key);
        void navigate({ to: '/loops/$key', params: { key: created.loop.key } });
        if (mode === 'duplicate') onClose();
      }
    } catch (error) {
      if (toApiError(error).kind === 'version_conflict' && loop) {
        await invalidateLoopDefinitions(loop.key);
        const now = latest();
        if (now) rebase.current = now;
        const def = (now?.detail.draft ?? now?.detail.current)?.definition;
        setConflict({ name: now?.name ?? loop.name, instructions: def?.instructions ?? '' });
      } else {
        applyProblem(error);
      }
    } finally {
      setPending(false);
    }
  }

  const errorProps = (field: string, id: string) =>
    errors[field] === undefined
      ? {}
      : { 'aria-invalid': true as const, 'aria-describedby': `${ids}-${id}-error` };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !pending) onClose();
      }}
    >
      <DialogContent data-testid="loop-dialog" data-mode={mode}>
        <DialogHeader>
          <DialogTitle className="text-[16px]">{TITLES[mode]}</DialogTitle>
          {mode === 'edit' && (
            <DialogDescription className="text-[12.5px] text-fg-3">
              Changes are saved to the draft. Publish it to run them.
            </DialogDescription>
          )}
        </DialogHeader>
        <DialogBody>
          {mode === 'new' && (
            <GroupField label="Start from">
              <div className="flex flex-wrap items-center gap-1.5">
                {(items ?? []).map((t) => (
                  <Chip
                    key={t.id}
                    pressed={state.template === t.id}
                    disabled={!t.available}
                    title={t.available ? undefined : unavailableText(t)}
                    onClick={() => {
                      setState((s) => withTemplate(s, t));
                      setErrors({});
                    }}
                  >
                    {t.name}
                  </Chip>
                ))}
                <Chip
                  pressed={state.template === null}
                  onClick={() => {
                    setState(withCustom);
                    setErrors({});
                  }}
                >
                  Custom
                </Chip>
              </div>
              {(items ?? [])
                .filter((t) => !t.available)
                .map((t) => (
                  <p key={t.id} className="text-sm text-fg-3">
                    {t.name}: {unavailableText(t)}
                  </p>
                ))}
            </GroupField>
          )}

          <Field
            label="Name"
            htmlFor={`${ids}-name`}
            error={errors['name']}
            errorId={`${ids}-name-error`}
          >
            <Input
              id={`${ids}-name`}
              ref={nameField}
              value={state.name}
              placeholder="What does this loop do?"
              maxLength={NAME_MAX}
              {...errorProps('name', 'name')}
              onChange={(e) => {
                set({ name: e.target.value });
                clearError('name');
              }}
            />
          </Field>

          <GroupField label="Runs">
            <div className="grid grid-cols-1 gap-2 min-[480px]:grid-cols-2">
              <OptionCard
                name={`${ids}-trigger`}
                checked
                title="On a schedule"
                description="Hourly, daily or weekly"
                onSelect={() => undefined}
              />
              <OptionCard
                name={`${ids}-trigger`}
                checked={false}
                disabled
                title="When something happens"
                description="Created by agents and templates; editing comes later"
                onSelect={() => undefined}
              />
            </div>
            <Select<ScheduleChoice>
              items={scheduleItems}
              value={state.schedule}
              disabled={state.keptTriggers !== null}
              onValueChange={(value) => {
                if (value === null) return;
                clearError('schedule');
                set({ schedule: value });
              }}
            >
              <SelectTrigger aria-label="When" className="w-full">
                <SelectValue />
              </SelectTrigger>
              <SelectContent>
                {scheduleItems.map((o) => (
                  <SelectItem key={o.value} value={o.value}>
                    {o.label}
                  </SelectItem>
                ))}
              </SelectContent>
            </Select>
            {state.keptTriggers !== null && (
              <p className="text-sm text-fg-3">
                This loop has {String(state.keptTriggers.length)} schedules; they stay as they are.
              </p>
            )}
            {state.schedule === 'event' && state.keptTriggers === null && (
              <p className="text-sm text-fg-3">
                Starts on {eventTypes.length === 1 ? 'this event' : 'these events'}:{' '}
                <span className="font-mono">{eventTypes.join(', ')}</span>. They stay as they are
                until you pick a schedule.
              </p>
            )}
            {state.schedule === 'custom' && state.keptTriggers === null && (
              <div className="grid grid-cols-1 gap-2 min-[480px]:grid-cols-2">
                <Input
                  ref={cronField}
                  aria-label="Cron pattern"
                  value={state.cron}
                  placeholder="15 7 * * 2"
                  className="font-mono"
                  {...(cronMessage === undefined
                    ? {}
                    : { 'aria-invalid': true, 'aria-describedby': `${ids}-cron-error` })}
                  onChange={(e) => {
                    set({ cron: e.target.value });
                    clearError('schedule');
                  }}
                />
                <Select
                  items={timezoneItems}
                  value={state.timezone}
                  onValueChange={(value) => {
                    if (value !== null) set({ timezone: value });
                  }}
                >
                  <SelectTrigger aria-label="Time zone" className="w-full">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    {timezoneItems.map((o) => (
                      <SelectItem key={o.value} value={o.value}>
                        {o.label}
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              </div>
            )}
            {cronMessage !== undefined && (
              <p id={`${ids}-cron-error`} className="text-sm text-bad-ink">
                {cronMessage}
              </p>
            )}
            {state.schedule !== 'manual' &&
              preview.data &&
              previewCron === wanted &&
              preview.data.fires.length > 0 && (
                <div className="text-sm text-fg-2">
                  <span className="text-fg-3">Next runs</span>
                  <ul aria-label="Next fires" className="mt-1 flex flex-wrap gap-x-3 gap-y-0.5">
                    {preview.data.fires.slice(0, 5).map((at) => (
                      <li key={at}>{fmtWhen(at, { timeZone: state.timezone })}</li>
                    ))}
                  </ul>
                </div>
              )}
          </GroupField>

          <Field
            label="Instructions"
            htmlFor={`${ids}-instructions`}
            error={errors['instructions']}
            errorId={`${ids}-instructions-error`}
          >
            <Textarea
              id={`${ids}-instructions`}
              rows={3}
              value={state.instructions}
              placeholder="Tell the agent what to do on every run and where to put the result"
              {...errorProps('instructions', 'instructions')}
              onChange={(e) => {
                set({ instructions: e.target.value });
                clearError('instructions');
              }}
            />
          </Field>

          {template && template.inputs.length > 0 && (
            <div className="grid grid-cols-1 gap-3 min-[480px]:grid-cols-2">
              {template.inputs.map((input) => {
                const field = `input:${input.name}`;
                const label = inputLabel(input.name, input.required);
                const wiring = errorProps(field, input.name);
                if (input.name === 'space') {
                  const spaceItems = (spaces.data?.items ?? [])
                    .filter((s) => !s.archived_at)
                    .map((s) => ({ value: s.id, label: s.name }));
                  return (
                    <Field
                      key={input.name}
                      label={label}
                      error={errors[field]}
                      errorId={`${ids}-${input.name}-error`}
                    >
                      <Select
                        items={spaceItems}
                        value={state.inputs[input.name] ?? null}
                        onValueChange={(value) => {
                          set({ inputs: { ...state.inputs, [input.name]: value ?? '' } });
                          clearError(field);
                        }}
                      >
                        <SelectTrigger aria-label={label} className="w-full" {...wiring}>
                          <SelectValue
                            placeholder={notesEnabled ? 'Choose a space' : 'Notes is not enabled'}
                          />
                        </SelectTrigger>
                        <SelectContent>
                          {spaceItems.map((o) => (
                            <SelectItem key={o.value} value={o.value}>
                              {o.label}
                            </SelectItem>
                          ))}
                        </SelectContent>
                      </Select>
                    </Field>
                  );
                }
                const numeric = input.type === 'integer';
                return (
                  <Field
                    key={input.name}
                    label={label}
                    htmlFor={`${ids}-${input.name}`}
                    error={errors[field]}
                    errorId={`${ids}-${input.name}-error`}
                  >
                    <Input
                      id={`${ids}-${input.name}`}
                      type={numeric ? 'number' : 'text'}
                      {...(numeric && typeof input.min === 'number' ? { min: input.min } : {})}
                      {...(numeric && typeof input.max === 'number' ? { max: input.max } : {})}
                      value={state.inputs[input.name] ?? ''}
                      {...wiring}
                      onChange={(e) => {
                        set({ inputs: { ...state.inputs, [input.name]: e.target.value } });
                        clearError(field);
                      }}
                    />
                  </Field>
                );
              })}
            </div>
          )}

          <div className="grid grid-cols-1 gap-3">
            <div className="flex flex-col content-start gap-3">
              {!isTemplate && (
                <GroupField label="Kind">
                  <Segmented
                    label="Kind"
                    value={state.kind}
                    options={KINDS}
                    onChange={(kind) => {
                      set({ kind });
                    }}
                  />
                </GroupField>
              )}
              {!isTemplate && state.kind === 'sandbox' && (
                <GroupField label="Agent">
                  <Segmented
                    label="Agent"
                    value={state.agent}
                    options={AGENTS}
                    onChange={(agent) => {
                      set({ agent });
                    }}
                  />
                </GroupField>
              )}
              {!isTemplate && state.kind === 'sandbox' && (
                <>
                  <Field label="Project" error={errors['project']} errorId={`${ids}-project-error`}>
                    <Select
                      items={projectItems}
                      value={state.project === '' ? NO_PROJECT : state.project}
                      onValueChange={(value) => {
                        if (value === null) return;
                        clearError('project');
                        set(
                          value === NO_PROJECT ? { project: '', branch: '' } : { project: value },
                        );
                      }}
                    >
                      <SelectTrigger
                        aria-label="Project"
                        className="w-full"
                        {...errorProps('project', 'project')}
                      >
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent>
                        {projectItems.map((o) => (
                          <SelectItem key={o.value} value={o.value}>
                            {o.label}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  </Field>
                  {state.legacyRepos && state.project === '' && (
                    <p className="text-sm text-fg-3">
                      This loop names repos directly; pick a project to publish a new version
                    </p>
                  )}
                  {state.project !== '' && (
                    <Field label="Branch (optional)" htmlFor={`${ids}-branch`}>
                      <Input
                        id={`${ids}-branch`}
                        value={state.branch}
                        placeholder="The project's own branch"
                        onChange={(e) => {
                          set({ branch: e.target.value });
                        }}
                      />
                    </Field>
                  )}
                </>
              )}
              <Field label="Results" error={errors['output']} errorId={`${ids}-output-error`}>
                {template ? (
                  <p className="text-md">{policySentence(template.output)}</p>
                ) : (
                  <Select
                    items={POLICY_ITEMS}
                    value={state.policy}
                    onValueChange={(value) => {
                      if (value !== null) set({ policy: value });
                    }}
                  >
                    <SelectTrigger aria-label="Results" className="w-full">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      {POLICY_ITEMS.map((p) => (
                        <SelectItem key={p.value} value={p.value}>
                          {p.label}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                )}
              </Field>
              {!isTemplate && state.policy === 'direct_above' && (
                <Field label="Confidence threshold (%)" htmlFor={`${ids}-threshold`}>
                  <Input
                    id={`${ids}-threshold`}
                    type="number"
                    min={1}
                    max={100}
                    value={state.threshold}
                    onChange={(e) => {
                      set({ threshold: e.target.value });
                      clearError('output');
                    }}
                  />
                </Field>
              )}
              {!isTemplate && tasksEnabled && (
                <Field label="Tasks">
                  <Select
                    items={TASK_ITEMS}
                    value={state.taskMode}
                    onValueChange={(value) => {
                      if (value === 'suggest' || value === 'create') set({ taskMode: value });
                    }}
                  >
                    <SelectTrigger aria-label="Tasks" className="w-full">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      <SelectItem value="suggest">Suggest tasks</SelectItem>
                      <SelectItem
                        value="create"
                        disabled={!isAdmin && state.taskMode !== 'create'}
                        title={isAdmin ? undefined : 'Only an admin can let a loop create tasks'}
                      >
                        Create tasks
                      </SelectItem>
                    </SelectContent>
                  </Select>
                </Field>
              )}
              {(template || writeChoices.length > 0) && (
                <GroupField label="It can write" error={errors['writes']}>
                  {template ? (
                    <ReadOnlyTags tags={template.writes.map(toolName)} />
                  ) : (
                    <div className="flex flex-col">
                      {writeChoices.map((s) => (
                        <CheckLine
                          key={s.id}
                          label={s.label}
                          checked={state.writes.includes(s.id)}
                          onChange={() => {
                            set({ writes: toggle(state.writes, s.id) });
                          }}
                        />
                      ))}
                    </div>
                  )}
                </GroupField>
              )}
              {pluginFieldVisible(state, catalog) && (
                <GroupField label="Plugin tools" error={errors['pluginTools']}>
                  {catalog === undefined ? (
                    <p className="text-sm text-fg-3">
                      {pluginTools.isError
                        ? 'Could not load the plugin tools.'
                        : 'Loading plugin tools'}
                    </p>
                  ) : (
                    <div className="flex flex-col gap-2">
                      {picker.groups.map((g) => (
                        <div key={g.plugin} className="flex flex-col">
                          <span className="text-sm text-fg-2">{g.name}</span>
                          {g.tools.map((t) => (
                            <CheckLine
                              key={t.name}
                              label={t.title}
                              checked={t.checked}
                              disabled={t.disabled}
                              note={[
                                t.access === 'write' ? 'writes' : 'reads',
                                t.problem ??
                                  (t.access === 'write'
                                    ? 'Held for review, whatever the result policy says'
                                    : null),
                              ]
                                .filter((x) => x !== null)
                                .join(' · ')}
                              onChange={() => {
                                set(withPluginTool(state, t, !t.checked));
                                clearError('pluginTools');
                                clearError('writes');
                              }}
                            />
                          ))}
                        </div>
                      ))}
                      {picker.unavailable.map((u) => (
                        <div
                          key={`${u.name}:${u.access}`}
                          className="flex flex-wrap items-center gap-2 text-md"
                        >
                          <span className="text-bad-ink">{u.label}</span>
                          <span className="text-sm text-fg-3">
                            {u.changed
                              ? 'changed, remove it'
                              : 'plugin unavailable, kept until you remove it'}
                          </span>
                          <Button
                            size="sm"
                            type="button"
                            onClick={() => {
                              set(withoutPluginRef(state, u.name));
                              clearError('pluginTools');
                              clearError('writes');
                            }}
                          >
                            Remove
                          </Button>
                        </div>
                      ))}
                    </div>
                  )}
                </GroupField>
              )}
            </div>
          </div>

          {(tasksEnabled || state.taskRef !== '') && (
            <Field
              label="Task (optional)"
              htmlFor={`${ids}-task`}
              error={errors['taskRef']}
              errorId={`${ids}-taskRef-error`}
            >
              <Input
                id={`${ids}-task`}
                value={state.taskRef}
                placeholder="T-12"
                className="max-w-40"
                {...errorProps('taskRef', 'taskRef')}
                onChange={(e) => {
                  set({ taskRef: e.target.value });
                  clearError('taskRef');
                }}
              />
            </Field>
          )}

          {errors['form'] !== undefined && (
            <p role="alert" className="text-sm text-bad-ink">
              {errors['form']}
            </p>
          )}
          {conflict && (
            <div
              role="alert"
              className="flex flex-col gap-2 rounded-md border border-warn bg-sunken px-3 py-2.5 text-sm"
            >
              <p className="font-medium">This loop changed while you were editing it.</p>
              <p className="text-fg-2">
                Their name: <b className="font-medium text-fg">{conflict.name}</b>
              </p>
              <p className="text-fg-2">
                Their instructions:{' '}
                <span className="whitespace-pre-wrap text-fg">{conflict.instructions}</span>
              </p>
              <div className="flex gap-2">
                <Button
                  size="sm"
                  onClick={() => {
                    setConflict(null);
                    void submit();
                  }}
                >
                  Keep mine
                </Button>
                <Button
                  size="sm"
                  onClick={() => {
                    set({ name: conflict.name, instructions: conflict.instructions });
                    if (rebase.current) setOrigin(rebase.current);
                    rebase.current = null;
                    setConflict(null);
                  }}
                >
                  Use theirs
                </Button>
              </div>
            </div>
          )}
        </DialogBody>
        <DialogFooter className="sticky bottom-0 bg-surface">
          <Button onClick={onClose}>Cancel</Button>
          <Button
            variant="primary"
            disabled={write.disabled || pending || (mode === 'edit' && !items)}
            title={write.label ?? undefined}
            onClick={() => void submit()}
          >
            <Icon icon={Repeat} size={14} />
            {SUBMIT[mode]}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function ReadOnlyTags({ tags }: { tags: string[] }) {
  if (tags.length === 0) return <p className="text-sm text-fg-3">Nothing</p>;
  return (
    <div className="flex flex-wrap gap-1.5">
      {tags.map((t) => (
        <Pill key={t}>{t}</Pill>
      ))}
    </div>
  );
}

function CheckLine({
  label,
  checked,
  onChange,
  disabled = false,
  note,
}: {
  label: string;
  checked: boolean;
  onChange: () => void;
  disabled?: boolean;
  /** A faint line after the label (what the tool does, or why it is off). */
  note?: string;
}) {
  const id = useId();
  return (
    <div className="flex flex-wrap items-center gap-2 py-[3px] text-md">
      <Checkbox id={id} checked={checked} disabled={disabled} onCheckedChange={onChange} />
      <label htmlFor={id} className={disabled ? 'text-fg-3' : undefined}>
        {label}
      </label>
      {note !== undefined && note !== '' && <span className="text-sm text-fg-3">{note}</span>}
    </div>
  );
}
