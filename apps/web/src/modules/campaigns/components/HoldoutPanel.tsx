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
  Pill,
  Textarea,
} from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { EntityChip, notify, Panel, usePluginEnabled } from '@/shell/sdk';
import { experimentQuery, moduleCodeOf, setExperiment } from '../api';
import {
  blankHoldoutForm,
  experimentLinked,
  holdoutSummary,
  liftUnavailableText,
  parseAbKey,
  parseHoldoutForm,
  signedPercent,
  type HoldoutForm,
} from '../holdout-model';
import type { Campaign, Experiment, SetExperiment } from '../types';
import { actionErrorText } from './action-error';
import { Field } from './NewCampaignDialog';

const CONFLICT_TEXT =
  'This campaign changed while you were editing. Its latest version is loaded; try again.';

/** A refused write: a stale version has its own line, the rest go through `actionErrorText`. */
function failureText(error: unknown): string {
  const e = toApiError(error);
  if ((e.status === 409 || e.status === 412) && moduleCodeOf(e) === undefined) return CONFLICT_TEXT;
  return actionErrorText(error);
}

/**
 * The holdout and A/B panel of the Readout tab (mockup `cpHoldout`, `cpHold`): the randomised
 * comparison that shows cause where the observational pre/post cannot. Empty it offers to link an
 * A/B test or define a holdout; linked it shows the test (title and status), the holdout and the
 * lift labelled "Causal" with its 95% interval. `ab` is `null` when the caller cannot read the
 * test, which reads as no link. `editable` is the page's edit right (`canEdit`, never a closed
 * campaign). With the A/B Tests plugin off (PL7) the test link, the picker and the lift are
 * hidden and only the holdout remains.
 */
export function HoldoutPanel({ campaign, editable }: { campaign: Campaign; editable: boolean }) {
  const abOn = usePluginEnabled('ab-tests');
  const experiment = useQuery(experimentQuery(campaign.key));
  const [mode, setMode] = useState<'link' | 'define'>();
  const [problem, setProblem] = useState<string>();
  const save = useMutation({
    mutationFn: (body: SetExperiment) => setExperiment(campaign.key, body, campaign.version),
    onSuccess: () => {
      setMode(undefined);
      setProblem(undefined);
    },
    onError: (error) => {
      if (toApiError(error).status === 403) notify({ title: actionErrorText(error) });
      setProblem(failureText(error));
    },
  });
  const run = (body: SetExperiment): void => {
    setProblem(undefined);
    save.mutate(body);
  };

  const data = abOn || !experiment.data ? experiment.data : withoutAb(experiment.data);
  return (
    <Panel title="Holdout or A/B test">
      {experiment.isPending ? (
        <p role="status" className="text-sm text-fg-3">
          Loading the holdout…
        </p>
      ) : experiment.isError || !data ? (
        <div role="alert" className="flex flex-col items-start gap-2 text-sm text-bad-ink">
          Could not load the holdout.
          <Button
            size="sm"
            onClick={() => {
              void experiment.refetch();
            }}
          >
            Try again
          </Button>
        </div>
      ) : (
        <div className="flex flex-col gap-2.5">
          {experimentLinked(data) ? (
            <Linked
              data={data}
              abOn={abOn}
              editable={editable}
              busy={save.isPending}
              onClear={() => {
                run({ ab_key: null, holdout: null });
              }}
            />
          ) : mode === 'link' && abOn ? (
            <LinkForm
              busy={save.isPending}
              onSubmit={(abKey) => {
                run({ ab_key: abKey, holdout: null });
              }}
              onCancel={() => {
                setMode(undefined);
                setProblem(undefined);
              }}
            />
          ) : (
            <div className="flex flex-col items-center gap-2.5 py-3 text-center">
              <p className="text-sm text-fg-3">
                No holdout yet. A held-out group lets this campaign show cause, not only change.
              </p>
              {editable ? (
                <div className="flex gap-2">
                  {abOn ? (
                    <Button
                      size="sm"
                      onClick={() => {
                        setProblem(undefined);
                        setMode('link');
                      }}
                    >
                      Link A/B test
                    </Button>
                  ) : null}
                  <Button
                    size="sm"
                    onClick={() => {
                      setProblem(undefined);
                      setMode('define');
                    }}
                  >
                    Define holdout
                  </Button>
                </div>
              ) : null}
            </div>
          )}
          {problem && mode !== 'define' ? (
            <p role="alert" className="text-[12.5px] text-bad-ink">
              {problem}
            </p>
          ) : null}
        </div>
      )}
      {mode === 'define' ? (
        <HoldoutDialog
          campaign={campaign}
          busy={save.isPending}
          problem={problem}
          onSave={(holdout) => {
            run({ ab_key: null, holdout });
          }}
          onClose={() => {
            setMode(undefined);
            setProblem(undefined);
          }}
        />
      ) : null}
    </Panel>
  );
}

/** The experiment as the page sees it while A/B Tests is off: the holdout alone. */
function withoutAb(data: Experiment): Experiment {
  return { ...data, ab: null, lift: null, lift_unavailable: null };
}

function Linked({
  data,
  abOn,
  editable,
  busy,
  onClear,
}: {
  data: Experiment;
  abOn: boolean;
  editable: boolean;
  busy: boolean;
  onClear: () => void;
}) {
  const { ab, holdout, lift, lift_unavailable } = data;
  return (
    <>
      {ab ? (
        <div className="flex flex-wrap items-center gap-2.5 text-[12.5px]">
          <EntityChip refId={ab.key} title={ab.title} />
          <Pill>{ab.status}</Pill>
          <span className="flex-1 text-fg-3">
            A randomised comparison, so this one shows cause where the pre/post above cannot.
          </span>
          {editable ? (
            <Button size="sm" variant="ghost" disabled={busy} onClick={onClear}>
              <span className="sr-only">Unlink A/B test</span>
              <span aria-hidden>Remove</span>
            </Button>
          ) : null}
        </div>
      ) : null}
      {holdout ? (
        <div className="flex flex-wrap items-center gap-2.5 text-[12.5px]">
          <Pill>Holdout</Pill>
          <span className="flex-1 text-fg-3">{holdoutSummary(holdout)}</span>
          {editable ? (
            <Button size="sm" variant="ghost" disabled={busy} onClick={onClear}>
              <span className="sr-only">Remove holdout</span>
              <span aria-hidden>Remove</span>
            </Button>
          ) : null}
        </div>
      ) : null}
      {!abOn ? null : lift ? (
        <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1 text-[13px]">
          <Pill variant={lift.interim ? undefined : 'ship'}>
            {lift.interim ? 'Interim' : 'Causal'}
          </Pill>
          <span>
            Relative lift <b className="font-semibold">{signedPercent(lift.relative_lift)}</b>
          </span>
          <span className="text-[12.5px] text-fg-3">
            {`95% interval ${signedPercent(lift.ci_low)} to ${signedPercent(lift.ci_high)}`}
          </span>
        </div>
      ) : (
        <p className="text-[12.5px] text-fg-3">{liftUnavailableText(lift_unavailable)}</p>
      )}
    </>
  );
}

function LinkForm({
  busy,
  onSubmit,
  onCancel,
}: {
  busy: boolean;
  onSubmit: (abKey: string) => void;
  onCancel: () => void;
}) {
  const id = useId();
  const [text, setText] = useState('');
  const [error, setError] = useState<string>();
  return (
    <form
      className="flex flex-col gap-2"
      onSubmit={(event) => {
        event.preventDefault();
        const key = parseAbKey(text);
        if (key === null) setError('Enter a test key like AB-13.');
        else {
          setError(undefined);
          onSubmit(key);
        }
      }}
    >
      <Field label="A/B test key" id={`${id}-key`}>
        <Input
          id={`${id}-key`}
          value={text}
          placeholder="AB-13"
          aria-invalid={error ? true : undefined}
          onChange={(event) => {
            setText(event.target.value);
          }}
        />
      </Field>
      {error ? (
        <p role="alert" className="text-[12.5px] text-bad-ink">
          {error}
        </p>
      ) : null}
      <div className="flex gap-2">
        <Button type="submit" size="sm" variant="primary" disabled={busy}>
          Link
        </Button>
        <Button type="button" size="sm" onClick={onCancel}>
          Cancel
        </Button>
      </div>
    </form>
  );
}

function HoldoutDialog({
  campaign,
  busy,
  problem,
  onSave,
  onClose,
}: {
  campaign: Campaign;
  busy: boolean;
  problem: string | undefined;
  onSave: (holdout: NonNullable<SetExperiment['holdout']>) => void;
  onClose: () => void;
}) {
  const id = useId();
  const [form, setForm] = useState<HoldoutForm>(() => blankHoldoutForm(campaign.audience));
  const [error, setError] = useState<string>();
  const set = (field: keyof HoldoutForm) => (value: string) => {
    setForm((f) => ({ ...f, [field]: value }));
  };
  const shown = error ?? problem;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent className="max-w-[480px]">
        <form
          noValidate
          onSubmit={(event) => {
            event.preventDefault();
            const parsed = parseHoldoutForm(form);
            if (!parsed.ok) setError(parsed.error);
            else {
              setError(undefined);
              onSave(parsed.value);
            }
          }}
        >
          <DialogHeader>
            <DialogTitle className="text-[16px]">Define holdout</DialogTitle>
            <DialogDescription className="text-sm text-fg-3">
              {campaign.key}. Part of the audience is not contacted, so the lift can be measured.
            </DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <Field label="Audience" id={`${id}-audience`}>
              <Input
                id={`${id}-audience`}
                value={form.audience}
                placeholder="Who can be held out?"
                onChange={(event) => {
                  set('audience')(event.target.value);
                }}
              />
            </Field>
            <div className="grid grid-cols-2 gap-3">
              <Field label="Size" id={`${id}-size`} hint="Percent, 1 to 50.">
                <Input
                  id={`${id}-size`}
                  type="number"
                  min={1}
                  max={50}
                  value={form.size}
                  onChange={(event) => {
                    set('size')(event.target.value);
                  }}
                />
              </Field>
              <Field label="Duration" id={`${id}-days`} hint="Days, 1 to 365.">
                <Input
                  id={`${id}-days`}
                  type="number"
                  min={1}
                  max={365}
                  value={form.days}
                  onChange={(event) => {
                    set('days')(event.target.value);
                  }}
                />
              </Field>
            </div>
            <Field label="Note" id={`${id}-note`}>
              <Textarea
                id={`${id}-note`}
                rows={2}
                value={form.note}
                placeholder="How the group is chosen, and what it must not see"
                onChange={(event) => {
                  set('note')(event.target.value);
                }}
              />
            </Field>
            {shown ? (
              <p role="alert" className="text-[12.5px] text-bad-ink">
                {shown}
              </p>
            ) : null}
          </DialogBody>
          <DialogFooter>
            <Button type="button" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={busy}>
              Save holdout
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
