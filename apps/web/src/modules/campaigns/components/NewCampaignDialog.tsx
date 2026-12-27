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
} from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { X } from 'lucide-react';
import { useId, useRef, useState, type ReactNode } from 'react';
import { notify, useAllPeople, useCurrentUser } from '@/shell/sdk';
import { createCampaign, isProposed, moduleCodeOf, patchCampaign, templatesQuery } from '../api';
import { useCompanyCurrency } from '../hooks/useCompanyCurrency';
import type { FollowUpDraft } from '../measure-model';
import { ERROR_MESSAGE, slugError, toMinor, TYPE_COLOR } from '../model';
import type { Campaign, CreateCampaign, Proposed, Template } from '../types';
import { actionErrorText } from './action-error';
import { CurrencyHint, UnitInput } from './CurrencyParts';
import { SELECT_CLASS } from './ListControls';

/**
 * The mockup's 780px modal. `DialogContent` sets its own `w-[min(560px, ...)]` from 600px up,
 * which a `max-w` cannot widen, so the width itself is overridden (as the new-task window does).
 */
export const DIALOG_WIDTH = '@min-[600px]:w-[min(780px,calc(100%-32px))]';

const addDays = (days: number): string => {
  const d = new Date();
  d.setUTCDate(d.getUTCDate() + days);
  return d.toISOString().slice(0, 10);
};

export function Field({
  label,
  id,
  hint,
  children,
}: {
  label: string;
  id: string;
  hint?: string;
  children: ReactNode;
}) {
  return (
    <div className="flex flex-col gap-[5px]">
      <label htmlFor={id} className="text-sm font-medium text-fg-2">
        {label}
      </label>
      {children}
      {hint ? <span className="text-[12px] text-fg-3">{hint}</span> : null}
    </div>
  );
}

/** The template cards (mockup `.cp-tpl .opt`): label, channels, metric and starter task count. */
function TemplateCards({
  templates,
  selected,
  onPick,
}: {
  templates: readonly Template[];
  selected: string | undefined;
  onPick: (template: Template) => void;
}) {
  return (
    <div
      role="group"
      aria-label="Type template"
      className="grid grid-cols-2 gap-2 min-[700px]:grid-cols-3"
    >
      {templates.map((t) => (
        <button
          key={t.id}
          type="button"
          aria-pressed={selected === t.id}
          className="flex flex-col gap-0.5 rounded-lg border border-line-2 px-2.5 py-2 text-left hover:border-fg-3 aria-pressed:border-accent aria-pressed:bg-accent-soft aria-pressed:shadow-[0_0_0_1px_var(--accent)]"
          onClick={() => {
            onPick(t);
          }}
        >
          <b className="text-[13px] font-semibold">
            <i
              aria-hidden="true"
              className="mr-1.5 inline-block size-2 rounded-[2px]"
              style={{ background: TYPE_COLOR[t.type] }}
            />
            {t.label}
          </b>
          <span className="text-[11.5px] text-fg-2">
            {t.channels.length > 0 ? t.channels.join(', ') : 'Your own channels'}
          </span>
          <span className="text-[11.5px] text-fg-2">
            {t.goal_suggestion?.label ?? 'No goal suggested'} · {t.milestone_tasks.length} starter
            tasks
          </span>
        </button>
      ))}
    </div>
  );
}

/** Editable channel tags (plan R1): Enter or a comma adds, the x removes. */
export function ChannelTags({
  id,
  channels,
  onChange,
}: {
  id: string;
  channels: readonly string[];
  onChange: (channels: string[]) => void;
}) {
  const [draft, setDraft] = useState('');
  const commit = (text: string): void => {
    const name = text.trim();
    setDraft('');
    if (name !== '' && !channels.some((c) => c.toLowerCase() === name.toLowerCase()))
      onChange([...channels, name]);
  };
  return (
    <div className="flex flex-wrap items-center gap-1.5 rounded-sm border border-line-control bg-surface px-1.5 py-1">
      {channels.map((c) => (
        <span
          key={c}
          className="inline-flex items-center gap-1 rounded-sm bg-sunken py-0.5 pr-0.5 pl-1.5 text-sm"
        >
          {c}
          <button
            type="button"
            aria-label={`Remove ${c}`}
            className="inline-grid size-4 place-items-center rounded-xs text-fg-3 hover:bg-hover hover:text-fg"
            onClick={() => {
              onChange(channels.filter((x) => x !== c));
            }}
          >
            <Icon icon={X} size={12} />
          </button>
        </span>
      ))}
      <input
        id={id}
        value={draft}
        placeholder={channels.length === 0 ? 'Add a channel, press Enter' : 'Add a channel'}
        className="min-w-32 flex-1 bg-transparent px-1 py-0.5 text-md outline-none"
        onChange={(event) => {
          const value = event.target.value;
          if (value.endsWith(',')) commit(value.slice(0, -1));
          else setDraft(value);
        }}
        onKeyDown={(event) => {
          if (event.key === 'Enter') {
            event.preventDefault();
            commit(draft);
          }
        }}
        onBlur={() => {
          commit(draft);
        }}
      />
    </div>
  );
}

/** What a failed create says, and which field it belongs to. */
export function createErrorText(error: unknown): { field: 'slug' | 'form'; text: string } {
  const e = toApiError(error);
  const code = moduleCodeOf(e);
  const known = code === undefined ? undefined : ERROR_MESSAGE[code];
  return {
    field: code === 'campaigns.slug_taken' || code === 'campaigns.slug_locked' ? 'slug' : 'form',
    text: known ?? (e.message || 'Could not create the campaign.'),
  };
}

/**
 * The New campaign dialog (mockup `MODALS.cpNew`, plan task 7): a template, then the name, slug,
 * owner, budget, dates, audience, channels, goal and the reason when no tracked link applies.
 * A campaign starts as a draft; nothing goes live until it is launched. The agent draft is
 * disabled until the agent tools arrive (CM5).
 */
export function NewCampaignDialog({
  open,
  onOpenChange,
  initial,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Prefills name, type, owner, channels and audience (the follow-up draft of a closed campaign). */
  initial?: FollowUpDraft;
}) {
  const id = useId();
  const router = useRouter();
  const user = useCurrentUser();
  const templates = useQuery({ ...templatesQuery(), enabled: open });
  const people = useAllPeople();
  const [template, setTemplate] = useState<Template>();
  const [name, setName] = useState(initial?.name ?? '');
  const [slug, setSlug] = useState('');
  const [owner, setOwner] = useState<string | undefined>(initial?.owner);
  const [budget, setBudget] = useState('');
  const { currency, isReady, retry } = useCompanyCurrency();
  const [start, setStart] = useState(() => addDays(14));
  const [end, setEnd] = useState(() => addDays(74));
  const [audience, setAudience] = useState(initial?.audience ?? '');
  const [channels, setChannels] = useState<string[] | undefined>(initial?.channels);
  const [metric, setMetric] = useState<string>();
  const [target, setTarget] = useState('');
  const [goalDate, setGoalDate] = useState('');
  const [reason, setReason] = useState('');
  const [seedTasks, setSeedTasks] = useState(true);
  const [problem, setProblem] = useState<string>();
  const [slugProblem, setSlugProblem] = useState<string>();
  const [proposed, setProposed] = useState<Proposed>();
  const requestKey = useRef(newIdempotencyKey());
  const sentBody = useRef<string | undefined>(undefined);

  const list = templates.data ?? [];
  // Before a template is picked, the first one stands as the default (the mockup's "Launch").
  const active =
    template ??
    list.find((t) => t.type === (initial?.type ?? 'launch')) ??
    list.find((t) => t.type === 'launch') ??
    list[0];
  const metricOptions = [
    ...new Map(
      list.flatMap((t) =>
        t.goal_suggestion?.measurable
          ? [[t.goal_suggestion.metric_key, t.goal_suggestion.label] as const]
          : [],
      ),
    ),
  ];
  // A template's metric that cannot be measured is never pre-filled: the draft is created with
  // no goal and the hint says so (CM3a measurability).
  const suggested = (t: Template | undefined): string =>
    t?.goal_suggestion?.measurable ? t.goal_suggestion.metric_key : '';
  const unmeasurable = Boolean(active?.goal_suggestion && !active.goal_suggestion.measurable);
  const metricValue = metric ?? suggested(active);
  const channelValues = channels ?? active?.channels ?? [];

  const pick = (t: Template): void => {
    setTemplate(t);
    setChannels([...t.channels]);
    setMetric(suggested(t));
  };

  const reset = (): void => {
    requestKey.current = newIdempotencyKey();
    sentBody.current = undefined;
    setTemplate(undefined);
    setName(initial?.name ?? '');
    setSlug('');
    setOwner(initial?.owner);
    setBudget('');
    setStart(addDays(14));
    setEnd(addDays(74));
    setAudience(initial?.audience ?? '');
    setChannels(initial?.channels);
    setMetric(undefined);
    setTarget('');
    setGoalDate('');
    setReason('');
    setSeedTasks(true);
    setProblem(undefined);
    setSlugProblem(undefined);
    setProposed(undefined);
  };
  const close = (): void => {
    reset();
    onOpenChange(false);
  };

  const create = useMutation({
    /*
     * Two steps with different failure meanings. Creating the draft is the attempt: when it fails
     * nothing exists, and a retry may reuse its idempotency key. The tracking reason is a second
     * request on the draft that now exists (the create body has no `not_trackable_reason`): when
     * it fails, the campaign is still created, so the result keeps it and says what was not
     * saved. Only a creation failure reaches `onError`, so a retry never creates a second draft.
     */
    mutationFn: async (
      body: CreateCampaign,
    ): Promise<{ campaign: Campaign; followUp: string | undefined } | { proposed: Proposed }> => {
      const result = await createCampaign(body, requestKey.current);
      if (isProposed(result)) return { proposed: result };
      if (reason.trim() === '') return { campaign: result, followUp: undefined };
      try {
        await patchCampaign(result.key, { not_trackable_reason: reason.trim() }, result.version);
        return { campaign: result, followUp: undefined };
      } catch (error) {
        return { campaign: result, followUp: actionErrorText(error) };
      }
    },
    onSuccess: (result) => {
      if ('proposed' in result) {
        setProposed(result.proposed);
        return;
      }
      if (result.followUp !== undefined)
        notify({
          title: `Created ${result.campaign.key}, but the tracking reason was not saved`,
          description: `${result.followUp} Add it in Edit.`,
        });
      close();
      void router.navigate({
        to: '/campaigns/$key',
        params: { key: result.campaign.key },
      } as never);
    },
    onError: (error) => {
      if (!toApiError(error).retryable) {
        requestKey.current = newIdempotencyKey();
        sentBody.current = undefined;
      }
      const { field, text } = createErrorText(error);
      if (field === 'slug') setSlugProblem(text);
      else setProblem(text);
    },
  });

  const amount = Number(budget);
  const budgetAmount = Number.isFinite(amount) && amount > 0 ? amount : undefined;
  // A budget is money in the company currency, so only a typed budget waits for it to be known.
  const waitingForCurrency = budgetAmount !== undefined && !isReady;

  const submit = (): void => {
    setProblem(undefined);
    setSlugProblem(undefined);
    if (waitingForCurrency) return;
    if (name.trim() === '') {
      setProblem('Add a name to create the campaign.');
      return;
    }
    const slugMessage = slugError(slug.trim());
    if (slugMessage) {
      setSlugProblem(slugMessage);
      return;
    }
    const goalTarget = Number(target);
    const due = goalDate || end;
    const hasGoal = metricValue !== '' && Number.isFinite(goalTarget) && goalTarget > 0;
    if (hasGoal && due === '') {
      setProblem('Add a goal date, because this campaign has no end date.');
      return;
    }
    const body: CreateCampaign = {
      name: name.trim(),
      type: active?.type ?? 'other',
      owner: owner ?? user.id,
      start,
      end: end === '' ? null : end,
      channels: channelValues,
      seed_tasks: seedTasks,
      ...(active ? { template_id: active.id } : {}),
      ...(slug.trim() === '' ? {} : { slug: slug.trim() }),
      ...(audience.trim() === '' ? {} : { audience: audience.trim() }),
      ...(budgetAmount === undefined || currency === undefined
        ? {}
        : { budget_planned: { amount_minor: toMinor(budgetAmount), currency } }),
      ...(hasGoal ? { goal: { metric_key: metricValue, target: goalTarget, due_date: due } } : {}),
    };
    const text = JSON.stringify([body, reason]);
    if (sentBody.current !== text) {
      requestKey.current = newIdempotencyKey();
      sentBody.current = text;
    }
    create.mutate(body);
  };

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) close();
      }}
    >
      <DialogContent className={DIALOG_WIDTH}>
        <form
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          <DialogHeader>
            <DialogTitle className="text-[16px]">New campaign</DialogTitle>
            <DialogDescription className="text-sm text-fg-3">
              A campaign starts as a draft with the template’s channels, goal and starter tasks.
              Nothing goes live until you launch it.
            </DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            {proposed ? (
              <p
                role="status"
                className="rounded-sm bg-accent-soft px-2.5 py-1.5 text-sm text-accent-ink"
              >
                <b className="font-medium">Needs review.</b> The campaign was proposed as{' '}
                {proposed.proposal} and waits in the review queue before it is created.
              </p>
            ) : null}
            <div className="flex flex-col gap-[5px]">
              <span className="text-sm font-medium text-fg-2">Type template</span>
              {templates.isError ? (
                <p role="alert" className="text-sm text-bad-ink">
                  Could not load the templates. You can still create a campaign without one.
                </p>
              ) : templates.isPending ? (
                <p role="status" className="text-sm text-fg-3">
                  Loading templates…
                </p>
              ) : (
                <TemplateCards templates={list} selected={active?.id} onPick={pick} />
              )}
            </div>
            <Field label="Name" id={`${id}-name`}>
              <Input
                id={`${id}-name`}
                value={name}
                placeholder="What is this campaign called?"
                aria-invalid={problem === 'Add a name to create the campaign.' || undefined}
                onChange={(event) => {
                  setName(event.target.value);
                }}
              />
            </Field>
            <Field
              label="Slug (utm_campaign)"
              id={`${id}-slug`}
              hint="Set at creation and immutable once a tracked link exists."
            >
              <Input
                id={`${id}-slug`}
                className="font-mono"
                value={slug}
                placeholder="Leave empty to generate it from the key and name"
                aria-invalid={slugProblem ? true : undefined}
                onChange={(event) => {
                  setSlug(event.target.value);
                  setSlugProblem(undefined);
                }}
              />
              {slugProblem ? (
                <p role="alert" className="text-[12.5px] text-bad-ink">
                  {slugProblem}
                </p>
              ) : null}
            </Field>
            <div className="grid grid-cols-2 gap-3">
              <Field label="Owner" id={`${id}-owner`}>
                <select
                  id={`${id}-owner`}
                  className={SELECT_CLASS}
                  value={owner ?? user.id}
                  onChange={(event) => {
                    setOwner(event.target.value);
                  }}
                >
                  {(people.data ?? []).some((p) => p.id === user.id) ? null : (
                    <option value={user.id}>{user.name}</option>
                  )}
                  {(people.data ?? []).map((p) => (
                    <option key={p.id} value={p.id}>
                      {p.display_name}
                    </option>
                  ))}
                </select>
              </Field>
              <Field label="Budget" id={`${id}-budget`}>
                <UnitInput
                  id={`${id}-budget`}
                  unit={currency}
                  type="number"
                  min={0}
                  step="0.01"
                  value={budget}
                  placeholder="2500"
                  onChange={(event) => {
                    setBudget(event.target.value);
                  }}
                />
                {waitingForCurrency ? <CurrencyHint retry={retry} /> : null}
              </Field>
              <Field label="Start" id={`${id}-start`}>
                <Input
                  id={`${id}-start`}
                  type="date"
                  value={start}
                  onChange={(event) => {
                    setStart(event.target.value);
                  }}
                />
              </Field>
              <Field label="End" id={`${id}-end`}>
                <Input
                  id={`${id}-end`}
                  type="date"
                  value={end}
                  onChange={(event) => {
                    setEnd(event.target.value);
                  }}
                />
              </Field>
            </div>
            <Field label="Audience" id={`${id}-audience`}>
              <Input
                id={`${id}-audience`}
                value={audience}
                placeholder="Who is this for?"
                onChange={(event) => {
                  setAudience(event.target.value);
                }}
              />
            </Field>
            <Field label="Channels" id={`${id}-channels`}>
              <ChannelTags id={`${id}-channels`} channels={channelValues} onChange={setChannels} />
            </Field>
            <div className="grid grid-cols-3 gap-3">
              <Field
                label="Goal metric"
                id={`${id}-metric`}
                {...(unmeasurable && metricValue === ''
                  ? {
                      hint: "Not measured: this template's metric can't be measured yet; pick a goal after creating.",
                    }
                  : {})}
              >
                <select
                  id={`${id}-metric`}
                  className={SELECT_CLASS}
                  value={metricValue}
                  onChange={(event) => {
                    setMetric(event.target.value);
                  }}
                >
                  <option value="">No goal yet</option>
                  {metricOptions.map(([key, label]) => (
                    <option key={key} value={key}>
                      {label}
                    </option>
                  ))}
                </select>
              </Field>
              <Field label="Target" id={`${id}-target`}>
                <Input
                  id={`${id}-target`}
                  type="number"
                  min={1}
                  value={target}
                  placeholder="50"
                  onChange={(event) => {
                    setTarget(event.target.value);
                  }}
                />
              </Field>
              <Field label="Goal date" id={`${id}-goaldate`}>
                <Input
                  id={`${id}-goaldate`}
                  type="date"
                  value={goalDate || end}
                  onChange={(event) => {
                    setGoalDate(event.target.value);
                  }}
                />
              </Field>
            </div>
            <Field
              label="No tracked link applies"
              id={`${id}-reason`}
              hint="For example: brand, not trackable. Launching needs a tracked link or this reason."
            >
              <Input
                id={`${id}-reason`}
                value={reason}
                placeholder="brand, not trackable"
                onChange={(event) => {
                  setReason(event.target.value);
                }}
              />
            </Field>
            <div className="flex items-center gap-2 text-md">
              <Checkbox
                aria-label="Create the starter tasks"
                checked={seedTasks}
                onCheckedChange={(checked) => {
                  setSeedTasks(checked);
                }}
              />
              <span aria-hidden="true">
                Create the template’s starter tasks{' '}
                <span className="text-fg-3">
                  ({active ? active.milestone_tasks.length : 0} suggested tasks you can accept)
                </span>
              </span>
            </div>
            {problem ? (
              <p role="alert" className="text-[12.5px] text-bad-ink">
                {problem}
              </p>
            ) : null}
          </DialogBody>
          <DialogFooter>
            <Button type="button" onClick={close}>
              {proposed ? 'Close' : 'Cancel'}
            </Button>
            {proposed ? null : (
              <>
                <Button
                  type="submit"
                  variant="primary"
                  disabled={create.isPending || waitingForCurrency}
                >
                  Create draft
                </Button>
              </>
            )}
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
