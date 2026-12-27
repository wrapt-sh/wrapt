import { Button, Input, Textarea } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { useState } from 'react';
import { notify, usePluginEnabled } from '@/shell/sdk';
import { resultsQuery } from '../requests';
import { isDecisionGrade, shownSnapshot } from '../results-model';
import type { DecisionOutcome, Experiment, StopReason } from '../types';
import {
  decideExperiment,
  extendExperiment,
  iterateExperiment,
  rejectExperiment,
  replanExperiment,
  stopExperiment,
} from '../writes';
import { AbDialog } from './AbDialog';
import { Field, SELECT_CLASS, errorText, wholeNumber } from './form';

export interface DecideDialogProps {
  experiment: Experiment;
  outcome: DecisionOutcome;
  onClose: () => void;
}

const DECIDE_TITLE: Record<DecisionOutcome, string> = {
  ship: 'Ship variant',
  rollback: 'Roll back to control',
  iterate: 'Iterate',
};

/**
 * The decide modal (PRD-08 section 6 change 2): ship a variant, roll back or iterate, with a
 * sentence on why. Deciding while the result is not decision-grade is allowed, with a warning and
 * a reason on the record (the server asks for it too).
 */
export function DecideDialog({ experiment: e, outcome, onClose }: DecideDialogProps) {
  const navigate = useNavigate();
  const meetings = usePluginEnabled('meetings');
  const results = useQuery(resultsQuery(e.key, e.version));
  const snapshot = results.data ? shownSnapshot(results.data) : undefined;
  // The server asks for the reason whenever no frozen (decision-grade) result exists, running or
  // stopped.
  const early = !isDecisionGrade(snapshot);
  const treatments = e.variants.filter((v) => !v.is_control);
  const [variant, setVariant] = useState(treatments[0]?.key ?? '');
  const [why, setWhy] = useState('');
  const [now, setNow] = useState('');
  const [meeting, setMeeting] = useState('');
  const [problem, setProblem] = useState<string | undefined>();

  const decide = useMutation({
    mutationFn: async () => {
      const decided = await decideExperiment(
        e.key,
        {
          outcome,
          rationale: why.trim(),
          ...(outcome === 'ship' ? { variant_key: variant } : {}),
          ...(early ? { early_decision_reason: now.trim() } : {}),
          ...(!meetings || meeting.trim() === '' ? {} : { meeting_ref: meeting.trim() }),
        },
        e.version,
      );
      // Iterate is two steps on the server: the decision, then the prefilled draft (ABT-FR-29).
      if (outcome !== 'iterate') return { decided, draft: undefined };
      try {
        return { decided, draft: await iterateExperiment(e.key) };
      } catch (error) {
        notify({
          title: `${e.key} decided, but the next draft was not created`,
          description: errorText(error),
        });
        return { decided, draft: undefined };
      }
    },
    onSuccess: ({ draft }) => {
      notify({ title: draft ? `${e.key} decided: ${draft.key} created` : `${e.key} decided` });
      onClose();
      if (draft)
        void navigate({ to: '/ab/$ref', params: { ref: draft.key }, search: { tab: 'drafts' } });
    },
    onError: (error) => {
      setProblem(errorText(error));
    },
  });

  const submit = (): void => {
    if (why.trim() === '') {
      setProblem('Write why you decide this, in a sentence.');
      return;
    }
    if (early && now.trim() === '') {
      setProblem('The result is not decision-grade yet: say why you decide now.');
      return;
    }
    if (outcome === 'ship' && variant === '') {
      setProblem('Choose the variant to ship.');
      return;
    }
    setProblem(undefined);
    decide.mutate();
  };

  return (
    <AbDialog
      title={DECIDE_TITLE[outcome]}
      description={
        meetings
          ? 'Recorded on this test, on its task and on the meeting where you decided it.'
          : 'Recorded on this test and on its task.'
      }
      scope="overlay:ab-decide"
      error={problem}
      submitLabel="Record decision"
      pending={decide.isPending}
      onSubmit={submit}
      onClose={onClose}
    >
      {early ? (
        <p
          role="status"
          className="rounded-md border border-line bg-sunken px-3 py-2 text-md text-warn-ink"
        >
          The result is not decision-grade yet. Deciding now is allowed, but the reason is kept with
          the decision.
        </p>
      ) : null}
      {outcome === 'ship' ? (
        <Field label="Variant to ship">
          {(id) => (
            <select
              id={id}
              className={SELECT_CLASS}
              value={variant}
              onChange={(ev) => {
                setVariant(ev.target.value);
              }}
            >
              {treatments.map((v) => (
                <option key={v.key} value={v.key}>
                  {`${v.key} · ${v.name}`}
                </option>
              ))}
            </select>
          )}
        </Field>
      ) : null}
      <Field label="Why">
        {(id) => (
          <Textarea
            id={id}
            rows={3}
            value={why}
            placeholder="What the numbers said, and what you will do."
            onChange={(ev) => {
              setWhy(ev.target.value);
            }}
          />
        )}
      </Field>
      {early ? (
        <Field label="Why decide now">
          {(id) => (
            <Textarea
              id={id}
              rows={2}
              value={now}
              onChange={(ev) => {
                setNow(ev.target.value);
              }}
            />
          )}
        </Field>
      ) : null}
      {meetings ? (
        <Field label="Decided in meeting (optional)" hint="A meeting key, such as M-41.">
          {(id) => (
            <Input
              id={id}
              value={meeting}
              placeholder="M-41"
              onChange={(ev) => {
                setMeeting(ev.target.value);
              }}
            />
          )}
        </Field>
      ) : null}
    </AbDialog>
  );
}

export interface ExtendDialogProps {
  experiment: Experiment;
  /** "Extend" keeps the plan and moves the end date; "replan" declares a new sample size. */
  mode: 'extend' | 'replan';
  onClose: () => void;
}

/** The extend and re-plan modal: a new end date, or a new planned sample, each with a reason. */
export function ExtendDialog({ experiment: e, mode: initial, onClose }: ExtendDialogProps) {
  const [mode, setMode] = useState(initial);
  const [date, setDate] = useState('');
  const [units, setUnits] = useState(String(e.planned_units_per_arm ?? ''));
  const [reason, setReason] = useState('');
  const [problem, setProblem] = useState<string | undefined>();

  const save = useMutation({
    mutationFn: () => {
      if (mode === 'extend')
        return extendExperiment(
          e.key,
          { end_at: `${date}T00:00:00Z`, reason: reason.trim() },
          e.version,
        );
      return replanExperiment(
        e.key,
        { planned_units_per_arm: wholeNumber(units) ?? 0, reason: reason.trim() },
        e.version,
      );
    },
    onSuccess: () => {
      notify({ title: mode === 'extend' ? `${e.key} extended` : `${e.key} re-planned` });
      onClose();
    },
    onError: (error) => {
      setProblem(errorText(error));
    },
  });

  const submit = (): void => {
    if (mode === 'extend' && !/^\d{4}-\d{2}-\d{2}$/.test(date)) {
      setProblem('Pick the new end date.');
      return;
    }
    if (mode === 'replan' && (wholeNumber(units) ?? 0) <= 0) {
      setProblem('Plan a whole number of units per arm, above 0.');
      return;
    }
    if (reason.trim() === '') {
      setProblem('Say the reason: it is kept on the test.');
      return;
    }
    setProblem(undefined);
    save.mutate();
  };

  return (
    <AbDialog
      title="Extend or re-plan"
      description="Both are recorded with your reason. The test keeps running."
      scope="overlay:ab-extend"
      error={problem}
      submitLabel={mode === 'extend' ? 'Extend test' : 'Re-plan'}
      pending={save.isPending}
      onSubmit={submit}
      onClose={onClose}
    >
      <div role="group" aria-label="What to change" className="flex gap-1.5">
        {(
          [
            ['extend', 'Extend end date'],
            ['replan', 'Re-plan sample size'],
          ] as const
        ).map(([value, label]) => (
          <Button
            key={value}
            type="button"
            size="sm"
            variant={mode === value ? 'primary' : 'default'}
            aria-pressed={mode === value}
            onClick={() => {
              setMode(value);
              setProblem(undefined);
            }}
          >
            {label}
          </Button>
        ))}
      </div>
      {mode === 'extend' ? (
        <Field label="New end date">
          {(id) => (
            <Input
              id={id}
              type="date"
              value={date}
              onChange={(ev) => {
                setDate(ev.target.value);
              }}
            />
          )}
        </Field>
      ) : (
        <>
          <Field label="Planned units per arm">
            {(id) => (
              <Input
                id={id}
                inputMode="numeric"
                value={units}
                onChange={(ev) => {
                  setUnits(ev.target.value);
                }}
              />
            )}
          </Field>
          <p className="text-[12.5px] text-fg-3">
            Re-planning after you looked at the results is recorded on the decision, so a changed
            plan is never passed off as the original one.
          </p>
        </>
      )}
      <Field label="Reason">
        {(id) => (
          <Textarea
            id={id}
            rows={2}
            value={reason}
            onChange={(ev) => {
              setReason(ev.target.value);
            }}
          />
        )}
      </Field>
    </AbDialog>
  );
}

const STOP_REASONS: readonly (readonly [StopReason, string])[] = [
  ['reached_plan', 'The planned sample was reached'],
  ['end_date', 'The end date was reached'],
  ['guardrail', 'A guardrail moved against the plan'],
  ['srm', 'The arms do not split as planned (sample ratio mismatch)'],
  ['invalid', 'The test is invalid (a bug, a leak, a wrong audience)'],
  ['business', 'A business decision'],
];

/** The *Stop…* modal: why the running test stops (PRD-08), with an optional note. */
export function StopDialog({
  experiment: e,
  onClose,
}: {
  experiment: Experiment;
  onClose: () => void;
}) {
  const [reason, setReason] = useState<StopReason | ''>('');
  const [text, setText] = useState('');
  const [problem, setProblem] = useState<string | undefined>();
  const stop = useMutation({
    mutationFn: (why: StopReason) =>
      stopExperiment(
        e.key,
        { reason: why, ...(text.trim() === '' ? {} : { text: text.trim() }) },
        e.version,
      ),
    onSuccess: () => {
      notify({ title: `${e.key} stopped` });
      onClose();
    },
    onError: (error) => {
      setProblem(errorText(error));
    },
  });
  return (
    <AbDialog
      title="Stop test"
      description="Stopping ends the exposure. The results so far stay, and you can decide afterwards."
      scope="overlay:ab-stop"
      error={problem}
      submitLabel="Stop test"
      pending={stop.isPending}
      onSubmit={() => {
        if (reason === '') {
          setProblem('Choose why the test stops.');
          return;
        }
        setProblem(undefined);
        stop.mutate(reason);
      }}
      onClose={onClose}
    >
      <Field label="Reason">
        {(id) => (
          <select
            id={id}
            className={SELECT_CLASS}
            value={reason}
            onChange={(ev) => {
              setReason(ev.target.value as StopReason | '');
            }}
          >
            <option value="">Choose a reason…</option>
            {STOP_REASONS.map(([value, label]) => (
              <option key={value} value={value}>
                {label}
              </option>
            ))}
          </select>
        )}
      </Field>
      <Field label="Note (optional)">
        {(id) => (
          <Textarea
            id={id}
            rows={2}
            value={text}
            onChange={(ev) => {
              setText(ev.target.value);
            }}
          />
        )}
      </Field>
    </AbDialog>
  );
}

/** The *Reject…* modal: the reviewer's reason is required and goes back to the owner. */
export function RejectDialog({
  experiment: e,
  onClose,
}: {
  experiment: Experiment;
  onClose: () => void;
}) {
  const [reason, setReason] = useState('');
  const [problem, setProblem] = useState<string | undefined>();
  const reject = useMutation({
    mutationFn: () => rejectExperiment(e.key, { reason: reason.trim() }, e.version),
    onSuccess: () => {
      notify({ title: `${e.key} sent back to draft` });
      onClose();
    },
    onError: (error) => {
      setProblem(errorText(error));
    },
  });
  return (
    <AbDialog
      title="Send back to draft"
      description="The owner sees your reason, fixes the test and submits it again."
      scope="overlay:ab-reject"
      error={problem}
      submitLabel="Reject"
      pending={reject.isPending}
      onSubmit={() => {
        if (reason.trim() === '') {
          setProblem('Say what has to change: a rejection needs a reason.');
          return;
        }
        setProblem(undefined);
        reject.mutate();
      }}
      onClose={onClose}
    >
      <Field label="Reason">
        {(id) => (
          <Textarea
            id={id}
            rows={3}
            value={reason}
            onChange={(ev) => {
              setReason(ev.target.value);
            }}
          />
        )}
      </Field>
    </AbDialog>
  );
}
