import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { Button, Checkbox, Icon, Input, Textarea } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { useId, useRef, useState, type ReactNode } from 'react';
import { notify, Panel } from '@/shell/sdk';
import {
  createTemplate,
  deleteTemplate,
  moduleCodeOf,
  patchTemplate,
  templatesQuery,
} from '../api';
import { Field } from '../components/NewCampaignDialog';
import { SELECT_CLASS } from '../components/ListControls';
import { TYPE_COLOR, TYPE_OPTIONS, typeLabel } from '../model';
import {
  draftFromTemplate,
  draftIsDirty,
  emphasisOptions,
  emptyDraft,
  groupTemplates,
  sectionOptions,
  templateErrorText,
  toInput,
  toPatch,
  validateDraft,
  type TemplateDraft,
} from '../template-model';
import type { CampaignType, TemplateEditable, TemplateInput, TemplatePatch } from '../types';

const NEW = 'new';

const CONFLICT_TEXT =
  'Someone else changed this template, so your edits were not saved. They are still here: ' +
  'reload the latest version (this drops them), or copy them first.';

/**
 * One idempotency key per series of identical attempts: a retry of the same request (the app
 * retries network and server failures) reuses the key, so a lost response cannot do the write
 * twice; changed content is a different request and gets a fresh key. The key is made when the
 * user submits, never inside the mutation function.
 */
function useAttemptKey(): (content: unknown) => string {
  const attempt = useRef<{ content: string; key: string }>({ content: '', key: '' });
  return (content) => {
    const text = JSON.stringify(content);
    if (attempt.current.key === '' || attempt.current.content !== text) {
      attempt.current = { content: text, key: newIdempotencyKey() };
    }
    return attempt.current.key;
  };
}

function failureText(error: unknown): { text: string; conflict: boolean } {
  const e = toApiError(error);
  if (e.kind === 'version_conflict') return { text: CONFLICT_TEXT, conflict: true };
  return { text: templateErrorText(moduleCodeOf(e), e.status, e.message), conflict: false };
}

/** The metrics the loaded templates already suggest, as options for the key field. */
function knownMetrics(list: readonly TemplateEditable[]): { key: string; label: string }[] {
  const seen = new Map<string, string>();
  for (const t of list)
    if (t.goal_suggestion) seen.set(t.goal_suggestion.metric_key, t.goal_suggestion.label);
  return [...seen].map(([key, label]) => ({ key, label }));
}

/**
 * Admin > Campaigns > Templates (CMP-FR-02 V1, ADR-0107; mockup `adminCampaignsBody`): the
 * templates by type, built-in and custom, and the form of the chosen one. A save is a merge patch
 * with the template's own version (`If-Match`). A custom template can be created and deleted; a
 * built-in one can only be edited. Edits do not change campaigns already made.
 */
export function TemplateEditor() {
  const templates = useQuery(templatesQuery());
  const [selected, setSelected] = useState<string>();
  const list = templates.data ?? [];
  const groups = groupTemplates(list);
  const current =
    selected === NEW ? undefined : (list.find((t) => t.id === selected) ?? groups[0]?.templates[0]);
  const creating = selected === NEW;

  return (
    <Panel title="Campaign templates" note="A new campaign starts from its type’s template">
      {templates.isPending ? (
        <p role="status" className="text-sm text-fg-3">
          Loading the templates…
        </p>
      ) : templates.isError ? (
        <div role="alert" className="flex flex-col items-start gap-2 text-sm text-bad-ink">
          Could not load the templates.
          <Button
            size="sm"
            onClick={() => {
              void templates.refetch();
            }}
          >
            Try again
          </Button>
        </div>
      ) : (
        <div className="grid items-start gap-4 min-[901px]:grid-cols-[220px_minmax(0,1fr)]">
          <div className="flex flex-col gap-0.5">
            <ul aria-label="Templates" className="m-0 flex list-none flex-col gap-0.5 p-0">
              {groups.flatMap((group) =>
                group.templates.map((t) => (
                  <li key={t.id}>
                    <button
                      type="button"
                      aria-current={!creating && current?.id === t.id ? 'true' : undefined}
                      className={`flex h-[30px] w-full items-center gap-2 rounded-md px-2 text-left hover:bg-hover ${
                        !creating && current?.id === t.id
                          ? 'bg-sunken font-medium text-fg'
                          : 'text-fg-2'
                      }`}
                      onClick={() => {
                        setSelected(t.id);
                      }}
                    >
                      <i
                        aria-hidden="true"
                        className="size-2 flex-none rounded-xs"
                        style={{ background: TYPE_COLOR[group.type] }}
                      />
                      <span className="flex-1 truncate">{t.label}</span>
                      {t.built_in ? null : (
                        <span className="rounded-sm border border-line px-1 text-[11px] text-fg-3">
                          Custom
                        </span>
                      )}
                    </button>
                  </li>
                )),
              )}
            </ul>
            <Button
              size="sm"
              className="mt-2 self-start"
              onClick={() => {
                setSelected(NEW);
              }}
            >
              <Icon icon={Plus} size={14} />
              Add custom template
            </Button>
          </div>
          {creating ? (
            <CreateForm
              key="new"
              metrics={knownMetrics(list)}
              onCreated={(made) => {
                setSelected(made.id);
              }}
            />
          ) : current ? (
            <EditForm
              key={current.id}
              template={current}
              metrics={knownMetrics(list)}
              onDeleted={() => {
                setSelected(undefined);
              }}
            />
          ) : (
            <p className="text-sm text-fg-3">There are no templates yet.</p>
          )}
        </div>
      )}
    </Panel>
  );
}

function Fields({
  draft,
  setDraft,
  metrics,
  disabled,
  lead,
}: {
  draft: TemplateDraft;
  setDraft: (next: TemplateDraft) => void;
  metrics: { key: string; label: string }[];
  disabled: boolean;
  lead?: ReactNode;
}) {
  const id = useId();
  const errors = validateDraft(draft);
  const options = sectionOptions(draft.sections);
  const set = (patch: Partial<TemplateDraft>) => {
    setDraft({ ...draft, ...patch });
  };
  return (
    <>
      {lead}
      <Field label="Label" id={`${id}-label`}>
        <Input
          id={`${id}-label`}
          value={draft.label}
          disabled={disabled}
          aria-invalid={errors.label ? true : undefined}
          onChange={(event) => {
            set({ label: event.target.value });
          }}
        />
        {errors.label ? <span className="text-[12px] text-bad-ink">{errors.label}</span> : null}
      </Field>
      <Field label="Channels (comma separated)" id={`${id}-channels`}>
        <Input
          id={`${id}-channels`}
          value={draft.channels}
          placeholder="Email, LinkedIn"
          disabled={disabled}
          aria-invalid={errors.channels ? true : undefined}
          onChange={(event) => {
            set({ channels: event.target.value });
          }}
        />
        {errors.channels ? (
          <span className="text-[12px] text-bad-ink">{errors.channels}</span>
        ) : null}
      </Field>
      <Field
        label="Funnel emphasis"
        id={`${id}-emphasis`}
        hint="The stage of the funnel this kind of campaign is judged on. None means no emphasis."
      >
        <select
          id={`${id}-emphasis`}
          className={SELECT_CLASS}
          value={draft.emphasis}
          disabled={disabled}
          onChange={(event) => {
            set({ emphasis: event.target.value });
          }}
        >
          {emphasisOptions().map((o) => (
            <option key={o.value} value={o.value}>
              {o.label}
            </option>
          ))}
        </select>
      </Field>
      <Field
        label="Goal metric"
        id={`${id}-metric`}
        hint="A metric key from the catalog, such as MET-3. Leave it empty to suggest none."
      >
        <Input
          id={`${id}-metric`}
          list={`${id}-metrics`}
          value={draft.metric}
          disabled={disabled}
          onChange={(event) => {
            set({ metric: event.target.value });
          }}
        />
        <datalist id={`${id}-metrics`}>
          {metrics.map((m) => (
            <option key={m.key} value={m.key}>
              {m.label}
            </option>
          ))}
        </datalist>
      </Field>
      <Field label="Milestone tasks (one per line)" id={`${id}-tasks`}>
        <Textarea
          id={`${id}-tasks`}
          rows={5}
          value={draft.tasks}
          disabled={disabled}
          aria-invalid={errors.tasks ? true : undefined}
          onChange={(event) => {
            set({ tasks: event.target.value });
          }}
        />
        {errors.tasks ? <span className="text-[12px] text-bad-ink">{errors.tasks}</span> : null}
      </Field>
      <fieldset className="flex flex-col gap-[5px]">
        <legend className="text-sm font-medium text-fg-2">Sections on the campaign page</legend>
        <div className="flex flex-wrap gap-x-4 gap-y-1.5">
          {options.map((o) => (
            <label key={o.value} className="flex items-center gap-2 text-md">
              <Checkbox
                aria-label={o.label}
                checked={draft.sections.includes(o.value)}
                disabled={disabled}
                onCheckedChange={(checked) => {
                  set({
                    sections: checked
                      ? [...draft.sections, o.value]
                      : draft.sections.filter((s) => s !== o.value),
                  });
                }}
              />
              <span aria-hidden="true">{o.label}</span>
            </label>
          ))}
        </div>
      </fieldset>
      <p className="text-[12.5px] text-fg-3">Edits do not change existing campaigns.</p>
    </>
  );
}

function Problem({ text }: { text: string | undefined }) {
  return text ? (
    <p role="alert" className="text-[12.5px] text-bad-ink">
      {text}
    </p>
  ) : null;
}

function EditForm({
  template: latest,
  metrics,
  onDeleted,
}: {
  template: TemplateEditable;
  metrics: { key: string; label: string }[];
  onDeleted: () => void;
}) {
  // The draft keeps the template it was started from (its baseline and version). A refresh of the
  // query only moves `latest`; the baseline advances on a save or an explicit reload, so a patch
  // is always the user's own changes against the version they saw, and the server's 412 guards
  // anything changed elsewhere.
  const [template, setTemplate] = useState(latest);
  const [draft, setDraft] = useState(() => draftFromTemplate(latest));
  const [problem, setProblem] = useState<string>();
  const [kept, setKept] = useState<number>();
  const keyFor = useAttemptKey();
  const newerExists = latest.version > template.version;

  const save = useMutation({
    mutationFn: (v: { patch: TemplatePatch; version: number; key: string }) =>
      patchTemplate(template.id, v.patch, v.version, v.key),
    onSuccess: (saved) => {
      setProblem(undefined);
      setTemplate(saved);
      setDraft(draftFromTemplate(saved));
      notify({ title: `Template ${saved.label} saved` });
    },
    onError: (error) => {
      setProblem(failureText(error).text);
    },
  });
  const remove = useMutation({
    mutationFn: (key: string) => deleteTemplate(template.id, key),
    onSuccess: () => {
      notify({ title: 'Template deleted' });
      onDeleted();
    },
    onError: (error) => {
      setProblem(failureText(error).text);
    },
  });

  const valid = Object.keys(validateDraft(draft)).length === 0;
  const dirty = draftIsDirty(draft, template);
  const busy = save.isPending || remove.isPending;

  return (
    <form
      aria-label={`Edit ${template.label}`}
      className="flex flex-col gap-3"
      onSubmit={(event) => {
        event.preventDefault();
        if (valid && dirty && !busy) {
          setProblem(undefined);
          const patch = toPatch(draft, template);
          const version = template.version;
          save.mutate({ patch, version, key: keyFor({ patch, version }) });
        }
      }}
    >
      {newerExists && (kept !== latest.version || problem === CONFLICT_TEXT) ? (
        <div
          role="status"
          className="flex flex-wrap items-center gap-2 rounded-md border border-line bg-sunken px-3 py-2 text-[12.5px] text-fg-2"
        >
          <span className="flex-1">
            <strong className="font-medium text-fg">This template changed elsewhere</strong>{' '}
            (version {latest.version}; yours started from {template.version}). Reload it to see the
            change, or keep editing; saving then is refused until you reload.
          </span>
          <Button
            type="button"
            size="sm"
            onClick={() => {
              setTemplate(latest);
              setDraft(draftFromTemplate(latest));
              setProblem(undefined);
            }}
          >
            Reload latest
          </Button>
          <Button
            type="button"
            size="sm"
            variant="ghost"
            onClick={() => {
              setKept(latest.version);
            }}
          >
            Keep editing
          </Button>
        </div>
      ) : null}
      <Fields
        draft={draft}
        setDraft={setDraft}
        metrics={metrics}
        disabled={busy}
        lead={<p className="text-[12.5px] text-fg-3">Type: {typeLabel(template.type)}</p>}
      />
      <Problem text={problem} />
      <div className="flex flex-wrap items-center gap-2">
        <Button type="submit" size="sm" variant="primary" disabled={!valid || !dirty || busy}>
          Save changes
        </Button>
        {template.built_in ? (
          <span className="text-[12.5px] text-fg-3">
            Built-in templates can be edited but not deleted.
          </span>
        ) : (
          <Button
            size="sm"
            className="text-bad-ink"
            disabled={busy}
            onClick={() => {
              setProblem(undefined);
              remove.mutate(newIdempotencyKey());
            }}
          >
            Delete template
          </Button>
        )}
      </div>
    </form>
  );
}

function CreateForm({
  metrics,
  onCreated,
}: {
  metrics: { key: string; label: string }[];
  onCreated: (made: TemplateEditable) => void;
}) {
  const id = useId();
  const [draft, setDraft] = useState(emptyDraft);
  const [type, setType] = useState<CampaignType>('other');
  const [problem, setProblem] = useState<string>();

  const keyFor = useAttemptKey();

  const create = useMutation({
    mutationFn: (v: { body: TemplateInput; key: string }) => createTemplate(v.body, v.key),
    onSuccess: (made) => {
      notify({ title: `Template ${made.label} created` });
      onCreated(made);
    },
    onError: (error) => {
      setProblem(failureText(error).text);
    },
  });
  const valid = Object.keys(validateDraft(draft)).length === 0;

  return (
    <form
      aria-label="New custom template"
      className="flex flex-col gap-3"
      onSubmit={(event) => {
        event.preventDefault();
        if (valid && !create.isPending) {
          setProblem(undefined);
          const body = toInput(draft, type);
          create.mutate({ body, key: keyFor(body) });
        }
      }}
    >
      <Fields
        draft={draft}
        setDraft={setDraft}
        metrics={metrics}
        disabled={create.isPending}
        lead={
          <Field
            label="Type"
            id={`${id}-type`}
            hint="The type this template serves. The type cannot change later."
          >
            <select
              id={`${id}-type`}
              className={SELECT_CLASS}
              value={type}
              onChange={(event) => {
                setType(event.target.value as CampaignType);
              }}
            >
              {TYPE_OPTIONS.map((o) => (
                <option key={o.value} value={o.value}>
                  {o.label}
                </option>
              ))}
            </select>
          </Field>
        }
      />
      <Problem text={problem} />
      <div>
        <Button type="submit" size="sm" variant="primary" disabled={!valid || create.isPending}>
          Create template
        </Button>
      </div>
    </form>
  );
}
