import { toApiError } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useId, useRef, useState } from 'react';
import { notify, useAllPeople, useCurrentUser } from '@/shell/sdk';
import {
  isProposed,
  linksQuery,
  moduleCodeOf,
  patchCampaign,
  setGoal,
  templatesQuery,
} from '../api';
import {
  DIRECTION_LABEL,
  goalChanged,
  goalNeedsReason,
  goalReplacement,
  type GoalInput,
} from '../page-model';
import { currencyMismatchText, isCurrencyMismatch } from '../currency-model';
import { useCompanyCurrency } from '../hooks/useCompanyCurrency';
import { ERROR_MESSAGE, isClosed, slugError, slugLocked, toMinor } from '../model';
import type { Campaign, CampaignPatch, Proposed, SetGoal } from '../types';
import { actionErrorText } from './action-error';
import { CurrencyHint, UnitInput } from './CurrencyParts';
import { SELECT_CLASS } from './ListControls';
import { ChannelTags, DIALOG_WIDTH, Field } from './NewCampaignDialog';

export const SLUG_UNLOCKED_HINT = 'Set at creation and immutable once a tracked link exists.';
export const SLUG_LOCKED_HINT = 'Locked: a tracked link exists or the campaign has started.';

const major = (minor: number): string => String(minor / 100);

/** What changed between the campaign and the typed values, as a merge patch (nothing unchanged). */
export function buildPatch(
  campaign: Campaign,
  form: {
    name: string;
    slug: string;
    slugLocked: boolean;
    owner: string;
    start: string;
    end: string;
    budget: string;
    currency: string;
    audience: string;
    channels: readonly string[];
    reason: string;
  },
): CampaignPatch {
  const patch: CampaignPatch = {};
  if (form.name.trim() !== campaign.name) patch.name = form.name.trim();
  if (!form.slugLocked && form.slug.trim() !== campaign.slug) patch.slug = form.slug.trim();
  if (form.owner !== campaign.owner.id) patch.owner = form.owner;
  if (form.start !== '' && form.start !== campaign.start) patch.start = form.start;
  const end = form.end === '' ? null : form.end;
  if (end !== campaign.end) patch.end = end;
  const amount = Number(form.budget);
  const budget =
    form.budget.trim() === '' || !Number.isFinite(amount) || amount <= 0
      ? null
      : { amount_minor: toMinor(amount), currency: form.currency };
  // The budget is in the company currency (a fixed unit on the form): only a changed amount is
  // sent, so an old budget in another currency is never silently relabelled.
  if (budget?.amount_minor !== campaign.budget_planned?.amount_minor) patch.budget_planned = budget;
  if (form.audience.trim() !== campaign.audience) patch.audience = form.audience.trim();
  if (form.channels.join('\n') !== campaign.channels.join('\n'))
    patch.channels = [...form.channels];
  const reason = form.reason.trim() === '' ? null : form.reason.trim();
  if (reason !== campaign.not_trackable_reason) patch.not_trackable_reason = reason;
  return patch;
}

/**
 * The Edit dialog (plan task 9, R1): name, slug (locked once the campaign has started or a tracked
 * link exists), owner, budget, dates, audience, channels, the "no tracked link applies" reason and
 * the primary goal. A goal change after launch needs a reason, and the previous goal stays in the
 * goal history. A closed campaign cannot be edited.
 */
export function EditCampaignDialog({
  campaign,
  open,
  onOpenChange,
  onProposed,
}: {
  campaign: Campaign;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onProposed: (proposal: Proposed) => void;
}) {
  const id = useId();
  const user = useCurrentUser();
  const people = useAllPeople();
  const links = useQuery({ ...linksQuery(campaign.key), enabled: open });
  const templates = useQuery({ ...templatesQuery(), enabled: open });
  const locked = slugLocked(campaign, (links.data ?? []).length > 0);
  // The form starts from this snapshot, so the patch and its version are built against what the
  // person saw; a colleague's later change to a field they did not touch is not overwritten (the
  // stale version makes the server answer 412 instead).
  const [base, setBase] = useState(campaign);
  // A patch that became a proposal is not sent again when only the goal step has to be retried.
  const proposedRef = useRef<Proposed | undefined>(undefined);
  const goal = base.goal;

  const [name, setName] = useState(campaign.name);
  const [slug, setSlug] = useState(campaign.slug);
  const [owner, setOwner] = useState(campaign.owner.id);
  const [budget, setBudget] = useState(
    campaign.budget_planned ? major(campaign.budget_planned.amount_minor) : '',
  );
  const [start, setStart] = useState(campaign.start ?? '');
  const [end, setEnd] = useState(campaign.end ?? '');
  const [audience, setAudience] = useState(campaign.audience);
  const [channels, setChannels] = useState<string[]>(campaign.channels);
  const [noTrack, setNoTrack] = useState(campaign.not_trackable_reason ?? '');
  const [metric, setMetric] = useState(goal?.metric_key ?? '');
  const [target, setTarget] = useState(goal ? String(goal.target) : '');
  const [direction, setDirection] = useState<'up' | 'down'>(goal?.direction ?? 'up');
  const [dueDate, setDueDate] = useState(goal?.due_date ?? campaign.end ?? '');
  const [windowDays, setWindowDays] = useState<30 | 90>(goal?.window_days === 90 ? 90 : 30);
  const [reason, setReason] = useState('');
  const { currency, isReady, retry } = useCompanyCurrency();
  const [problem, setProblem] = useState<string>();
  const [mismatch, setMismatch] = useState(false);
  const [slugProblem, setSlugProblem] = useState<string>();
  const [reasonProblem, setReasonProblem] = useState<string>();

  const metricOptions = [
    ...new Map<string, string>([
      ...(goal ? [[goal.metric_key, goal.metric_name] as const] : []),
      ...(templates.data ?? []).flatMap((t) =>
        t.goal_suggestion?.measurable
          ? [[t.goal_suggestion.metric_key, t.goal_suggestion.label] as const]
          : [],
      ),
    ]),
  ];
  const closed = isClosed(campaign);
  // Only a changed budget is sent in money, so only then does the form wait for the currency.
  const budgetNeedsCurrency =
    budget.trim() !== (base.budget_planned ? major(base.budget_planned.amount_minor) : '');

  const save = useMutation({
    mutationFn: async (input: {
      patch: CampaignPatch;
      version: number;
      goal: SetGoal | undefined;
    }) => {
      let proposal = proposedRef.current;
      if (!proposal && Object.keys(input.patch).length > 0) {
        const result = await patchCampaign(campaign.key, input.patch, input.version);
        // The patch is applied: later attempts build on its result, so a failed goal step is
        // retried alone and never with the stale version.
        if (isProposed(result)) proposal = proposedRef.current = result;
        else setBase(result);
      }
      if (input.goal) await setGoal(campaign.key, input.goal);
      return proposal;
    },
    onSuccess: (proposal) => {
      if (proposal) onProposed(proposal);
      else notify({ title: `Saved ${campaign.key}` });
      onOpenChange(false);
    },
    onError: (error) => {
      const e = toApiError(error);
      if (e.status === 403) notify({ title: actionErrorText(error) });
      const text = actionErrorText(error);
      const code = moduleCodeOf(e);
      if (code === 'campaigns.slug_taken' || code === 'campaigns.slug_locked')
        setSlugProblem(ERROR_MESSAGE[code]);
      else if (code === 'campaigns.goal_reason_required') setReasonProblem(ERROR_MESSAGE[code]);
      else if (isCurrencyMismatch(e)) {
        setMismatch(true);
        setProblem(currencyMismatchText(currency));
      } else setProblem(text);
    },
  });

  const submit = (): void => {
    setProblem(undefined);
    setMismatch(false);
    setSlugProblem(undefined);
    setReasonProblem(undefined);
    if (budgetNeedsCurrency && currency === undefined) return;
    if (name.trim() === '') {
      setProblem('A campaign needs a name.');
      return;
    }
    if (!locked) {
      const message = slugError(slug.trim());
      if (message || slug.trim() === '') {
        setSlugProblem(message ?? 'Give the campaign a slug.');
        return;
      }
    }
    const patch = buildPatch(base, {
      name,
      slug,
      slugLocked: locked,
      owner,
      start,
      end,
      budget,
      currency: currency ?? '',
      audience,
      channels,
      reason: noTrack,
    });
    const goalTarget = Number(target);
    const typed: GoalInput | undefined =
      metric !== '' && target.trim() !== '' && Number.isFinite(goalTarget) && dueDate !== ''
        ? {
            metric_key: metric,
            target: goalTarget,
            direction,
            due_date: dueDate,
            window_days: windowDays,
          }
        : undefined;
    const goalChange = typed !== undefined && goalChanged(goal, typed);
    if (goalChange && goalNeedsReason(campaign.status) && reason.trim() === '') {
      setReasonProblem(ERROR_MESSAGE['campaigns.goal_reason_required']);
      return;
    }
    if (Object.keys(patch).length === 0 && !goalChange) {
      onOpenChange(false);
      return;
    }
    save.mutate({
      patch,
      version: base.version,
      goal: goalChange ? goalReplacement(goal, typed, reason) : undefined,
    });
  };

  const reasonShown = goalNeedsReason(campaign.status);
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className={DIALOG_WIDTH}>
        <form
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          <DialogHeader>
            <DialogTitle className="text-[16px]">Edit {campaign.key}</DialogTitle>
            <DialogDescription className="text-sm text-fg-3">
              {closed
                ? 'This campaign is closed and read-only.'
                : 'Change the plan. A goal change after launch needs a reason, and the previous goal stays in the goal history.'}
            </DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <fieldset disabled={closed} className="flex min-w-0 flex-col gap-3 border-0 p-0">
              <Field label="Name" id={`${id}-name`}>
                <Input
                  id={`${id}-name`}
                  value={name}
                  onChange={(event) => {
                    setName(event.target.value);
                  }}
                />
              </Field>
              <Field
                label="Slug (utm_campaign)"
                id={`${id}-slug`}
                hint={locked ? SLUG_LOCKED_HINT : SLUG_UNLOCKED_HINT}
              >
                <Input
                  id={`${id}-slug`}
                  className="font-mono"
                  value={slug}
                  disabled={locked}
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
                    value={owner}
                    onChange={(event) => {
                      setOwner(event.target.value);
                    }}
                  >
                    {(people.data ?? []).some((p) => p.id === campaign.owner.id) ? null : (
                      <option value={campaign.owner.id}>{campaign.owner.name}</option>
                    )}
                    {(people.data ?? []).map((p) => (
                      <option key={p.id} value={p.id}>
                        {p.display_name}
                      </option>
                    ))}
                  </select>
                </Field>
                <div className="flex flex-col gap-1.5">
                  <Field label="Budget" id={`${id}-budget`}>
                    <UnitInput
                      id={`${id}-budget`}
                      unit={currency}
                      invalid={mismatch}
                      type="number"
                      min={0}
                      step="0.01"
                      value={budget}
                      placeholder="2500"
                      onChange={(event) => {
                        setBudget(event.target.value);
                      }}
                    />
                  </Field>
                  {budgetNeedsCurrency && !isReady ? <CurrencyHint retry={retry} /> : null}
                </div>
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
                <ChannelTags id={`${id}-channels`} channels={channels} onChange={setChannels} />
              </Field>
              <Field
                label="No tracked link applies"
                id={`${id}-notrack`}
                hint="For example: brand, not trackable. Launching needs a tracked link or this reason."
              >
                <Input
                  id={`${id}-notrack`}
                  value={noTrack}
                  placeholder="brand, not trackable"
                  onChange={(event) => {
                    setNoTrack(event.target.value);
                  }}
                />
              </Field>
              <div className="grid grid-cols-3 gap-3">
                <Field label="Goal metric" id={`${id}-metric`}>
                  <select
                    id={`${id}-metric`}
                    className={SELECT_CLASS}
                    value={metric}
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
                    min={0}
                    step="any"
                    value={target}
                    onChange={(event) => {
                      setTarget(event.target.value);
                    }}
                  />
                </Field>
                <Field label="Goal date" id={`${id}-goaldate`}>
                  <Input
                    id={`${id}-goaldate`}
                    type="date"
                    value={dueDate}
                    onChange={(event) => {
                      setDueDate(event.target.value);
                    }}
                  />
                </Field>
                <Field label="Direction" id={`${id}-direction`}>
                  <select
                    id={`${id}-direction`}
                    className={SELECT_CLASS}
                    value={direction}
                    onChange={(event) => {
                      setDirection(event.target.value as 'up' | 'down');
                    }}
                  >
                    <option value="up">{DIRECTION_LABEL.up}</option>
                    <option value="down">{DIRECTION_LABEL.down}</option>
                  </select>
                </Field>
                <Field label="Result window" id={`${id}-window`}>
                  <select
                    id={`${id}-window`}
                    className={SELECT_CLASS}
                    value={windowDays}
                    onChange={(event) => {
                      setWindowDays(event.target.value === '90' ? 90 : 30);
                    }}
                  >
                    <option value="30">30 days</option>
                    <option value="90">90 days</option>
                  </select>
                </Field>
              </div>
              <Field
                label={
                  reasonShown
                    ? 'Reason for the goal change (required)'
                    : 'Reason for the goal change'
                }
                id={`${id}-reason`}
                hint={
                  reasonShown
                    ? 'Required after launch when the goal changes. The previous goal stays visible on the page.'
                    : 'Optional while the campaign is a draft or planned.'
                }
              >
                <Input
                  id={`${id}-reason`}
                  value={reason}
                  aria-invalid={reasonProblem ? true : undefined}
                  onChange={(event) => {
                    setReason(event.target.value);
                    setReasonProblem(undefined);
                  }}
                />
                {reasonProblem ? (
                  <p role="alert" className="text-[12.5px] text-bad-ink">
                    {reasonProblem}
                  </p>
                ) : null}
              </Field>
            </fieldset>
            {problem ? (
              <p role="alert" className="text-[12.5px] text-bad-ink">
                {problem}
              </p>
            ) : null}
          </DialogBody>
          <DialogFooter>
            <Button
              type="button"
              onClick={() => {
                onOpenChange(false);
              }}
            >
              Cancel
            </Button>
            {closed ? null : (
              <Button
                type="submit"
                variant="primary"
                disabled={
                  save.isPending || user.role === 'guest' || (budgetNeedsCurrency && !isReady)
                }
              >
                Save
              </Button>
            )}
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
