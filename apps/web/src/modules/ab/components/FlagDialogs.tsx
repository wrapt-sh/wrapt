import { Input, Textarea } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useState } from 'react';
import { notify } from '@/shell/sdk';
import { environmentExperiments, parseValue, ruleText, valueDraft } from '../flags-model';
import type { Flag, FlagEnvironment, NewFlagRule } from '../types';
import { archiveFlag, killFlag, setFlagRules } from '../writes';
import { AbDialog } from './AbDialog';
import { Field, SELECT_CLASS, errorText } from './form';

const flagError = (error: unknown): string => errorText(error, undefined, 'flag');

/** A value field in the flag's type: a true/false select, a text box, a JSON box. */
function ValueField({
  label,
  type,
  value,
  onChange,
}: {
  label: string;
  type: Flag['flag_type'];
  value: string;
  onChange: (next: string) => void;
}) {
  return (
    <Field label={label}>
      {(id) =>
        type === 'boolean' ? (
          <select
            id={id}
            className={SELECT_CLASS}
            value={value === 'false' ? 'false' : 'true'}
            onChange={(ev) => {
              onChange(ev.target.value);
            }}
          >
            <option value="true">true</option>
            <option value="false">false</option>
          </select>
        ) : type === 'json' ? (
          <Textarea
            id={id}
            rows={2}
            className="font-mono"
            value={value}
            onChange={(ev) => {
              onChange(ev.target.value);
            }}
          />
        ) : (
          <Input
            id={id}
            inputMode={type === 'number' ? 'decimal' : undefined}
            value={value}
            onChange={(ev) => {
              onChange(ev.target.value);
            }}
          />
        )
      }
    </Field>
  );
}

interface RuleDraft {
  uid: number;
  kind: 'force' | 'rollout';
  value: string;
  /** Percent, as typed. */
  share: string;
  condition?: unknown;
}

let nextUid = 1;

/**
 * The rules of one environment (`PATCH /ab/flags/{key}/rules/{environment}`): the hand-written
 * force and rollout rules in order, first match wins. Experiment rules belong to the registry:
 * they are shown, kept after these, and not editable. A rule's condition is kept as it is.
 */
export function RulesDialog({
  flag,
  env,
  onClose,
}: {
  flag: Flag;
  env: FlagEnvironment;
  onClose: () => void;
}) {
  const [rules, setRules] = useState<RuleDraft[]>(() =>
    env.rules
      .filter((r) => r.kind !== 'experiment' && r.id !== 'kill')
      .map((r) => ({
        uid: nextUid++,
        kind: r.kind === 'rollout' ? 'rollout' : 'force',
        value: valueDraft(flag.flag_type, r.value),
        share: r.coverage == null ? '100' : String(Math.round(r.coverage * 1000) / 10),
        ...(r.condition === undefined ? {} : { condition: r.condition }),
      })),
  );
  const [reason, setReason] = useState('');
  const [problem, setProblem] = useState<string | undefined>();
  const kept = env.rules.filter((r) => r.kind === 'experiment');

  const save = useMutation({
    mutationFn: (body: { rules: NewFlagRule[]; reason?: string }) =>
      setFlagRules(flag.key, env.environment, body, flag.version),
    onSuccess: () => {
      notify({ title: `${flag.slug}: rules of ${env.environment} saved` });
      onClose();
    },
    onError: (error) => {
      setProblem(flagError(error));
    },
  });

  const patch = (uid: number, next: Partial<RuleDraft>): void => {
    setRules((all) => all.map((r) => (r.uid === uid ? { ...r, ...next } : r)));
  };
  const move = (index: number, step: -1 | 1): void => {
    setRules((all) => {
      const to = index + step;
      if (to < 0 || to >= all.length) return all;
      const copy = [...all];
      const [item] = copy.splice(index, 1);
      if (item) copy.splice(to, 0, item);
      return copy;
    });
  };

  const submit = (): void => {
    const out: NewFlagRule[] = [];
    for (const [i, r] of rules.entries()) {
      const parsed = parseValue(flag.flag_type, r.value);
      if (!parsed.ok) {
        setProblem(`Rule ${String(i + 1)}: ${parsed.error}`);
        return;
      }
      if (r.kind === 'rollout') {
        const share = Number(r.share);
        if (r.share.trim() === '' || !Number.isFinite(share) || share < 0 || share > 100) {
          setProblem(`Rule ${String(i + 1)}: the share is from 0 to 100.`);
          return;
        }
        out.push({
          kind: 'rollout',
          value: parsed.value,
          coverage: Math.round(share * 10) / 1000,
          ...(r.condition === undefined ? {} : { condition: r.condition }),
        });
      } else {
        out.push({
          kind: 'force',
          value: parsed.value,
          ...(r.condition === undefined ? {} : { condition: r.condition }),
        });
      }
    }
    setProblem(undefined);
    save.mutate({ rules: out, ...(reason.trim() === '' ? {} : { reason: reason.trim() }) });
  };

  return (
    <AbDialog
      title={`Edit rules: ${env.environment}`}
      description="The first rule that matches serves its value. When none match, the flag serves its default."
      scope="overlay:ab-flag-rules"
      error={problem}
      submitLabel="Save rules"
      pending={save.isPending}
      onSubmit={submit}
      onClose={onClose}
    >
      {rules.length === 0 ? (
        <p className="text-fg-3">
          No rules: the flag serves the default ({valueDraft(flag.flag_type, flag.default_value)}).
        </p>
      ) : null}
      {rules.map((r, i) => {
        const n = String(i + 1);
        return (
          <div
            key={r.uid}
            role="group"
            aria-label={`Rule ${n}`}
            className="flex flex-col gap-2 rounded-md border border-line p-2.5"
          >
            <div className="grid grid-cols-2 gap-3 max-[640px]:grid-cols-1">
              <Field label={`Rule ${n} kind`}>
                {(id) => (
                  <select
                    id={id}
                    className={SELECT_CLASS}
                    value={r.kind}
                    onChange={(ev) => {
                      patch(r.uid, { kind: ev.target.value === 'rollout' ? 'rollout' : 'force' });
                    }}
                  >
                    <option value="force">Force a value</option>
                    <option value="rollout">Roll out to a share</option>
                  </select>
                )}
              </Field>
              {r.kind === 'rollout' ? (
                <Field label={`Rule ${n} share (%)`}>
                  {(id) => (
                    <Input
                      id={id}
                      inputMode="decimal"
                      value={r.share}
                      onChange={(ev) => {
                        patch(r.uid, { share: ev.target.value });
                      }}
                    />
                  )}
                </Field>
              ) : null}
            </div>
            <ValueField
              label={`Rule ${n} value`}
              type={flag.flag_type}
              value={r.value}
              onChange={(value) => {
                patch(r.uid, { value });
              }}
            />
            {r.condition === undefined || r.condition === null ? null : (
              <p className="font-mono text-xs text-fg-3">
                Applies to: {JSON.stringify(r.condition)}
              </p>
            )}
            <div className="flex flex-wrap gap-2 text-sm">
              <button
                type="button"
                className="text-fg-2 underline disabled:no-underline disabled:opacity-40"
                disabled={i === 0}
                onClick={() => {
                  move(i, -1);
                }}
              >
                {`Move rule ${n} up`}
              </button>
              <button
                type="button"
                className="text-fg-2 underline disabled:no-underline disabled:opacity-40"
                disabled={i === rules.length - 1}
                onClick={() => {
                  move(i, 1);
                }}
              >
                {`Move rule ${n} down`}
              </button>
              <button
                type="button"
                className="text-bad-ink underline"
                onClick={() => {
                  setRules((all) => all.filter((x) => x.uid !== r.uid));
                }}
              >
                {`Remove rule ${n}`}
              </button>
            </div>
          </div>
        );
      })}
      <div>
        <button
          type="button"
          className="text-md font-medium text-fg underline"
          onClick={() => {
            setRules((all) => [
              ...all,
              {
                uid: nextUid++,
                kind: 'force',
                value: flag.flag_type === 'boolean' ? 'true' : '',
                share: '100',
              },
            ]);
          }}
        >
          Add rule
        </button>
      </div>
      {kept.length > 0 ? (
        <p className="text-sm text-fg-3">
          After these, kept as they are: {kept.map(ruleText).join(', ')}.
        </p>
      ) : null}
      <Field label="Reason (optional)" hint="Goes into the change history.">
        {(id) => (
          <Input
            id={id}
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

/**
 * The kill switch of one environment, behind a confirmation: it serves the safe value to
 * everyone there and stops the tests that run on the flag in that environment. A reason is
 * required and goes into the history.
 */
export function KillDialog({
  flag,
  env,
  onClose,
}: {
  flag: Flag;
  env: FlagEnvironment;
  onClose: () => void;
}) {
  const [reason, setReason] = useState('');
  const [safe, setSafe] = useState(valueDraft(flag.flag_type, flag.default_value));
  const [problem, setProblem] = useState<string | undefined>();
  const tests = environmentExperiments(env);
  const kill = useMutation({
    mutationFn: (value: unknown) =>
      killFlag(
        flag.key,
        { environment: env.environment, reason: reason.trim(), value },
        flag.version,
      ),
    onSuccess: () => {
      notify({ title: `Kill switch on for ${flag.slug} in ${env.environment}` });
      onClose();
    },
    onError: (error) => {
      setProblem(flagError(error));
    },
  });
  return (
    <AbDialog
      title={`Kill switch: ${env.environment}`}
      description={
        tests.length > 0
          ? `Everyone in ${env.environment} gets the safe value at once. This stops ${tests.join(' and ')}, which ${tests.length === 1 ? 'runs' : 'run'} on this flag there.`
          : `Everyone in ${env.environment} gets the safe value at once. No test runs on this flag there.`
      }
      scope="overlay:ab-flag-kill"
      error={problem}
      submitLabel="Turn kill switch on"
      pending={kill.isPending}
      onSubmit={() => {
        if (reason.trim() === '') {
          setProblem('Say why the kill switch goes on.');
          return;
        }
        const parsed = parseValue(flag.flag_type, safe);
        if (!parsed.ok) {
          setProblem(`Safe value: ${parsed.error}`);
          return;
        }
        setProblem(undefined);
        kill.mutate(parsed.value);
      }}
      onClose={onClose}
    >
      <Field label="Reason" hint="Goes into the change history.">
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
      <ValueField label="Safe value" type={flag.flag_type} value={safe} onChange={setSafe} />
    </AbDialog>
  );
}

/** Archiving a flag no running test uses; an archived flag cannot be changed. */
export function ArchiveDialog({ flag, onClose }: { flag: Flag; onClose: () => void }) {
  const [problem, setProblem] = useState<string | undefined>();
  const archive = useMutation({
    mutationFn: () => archiveFlag(flag.key, flag.version),
    onSuccess: () => {
      notify({ title: `${flag.slug} archived` });
      onClose();
    },
    onError: (error) => {
      setProblem(flagError(error));
    },
  });
  return (
    <AbDialog
      title="Archive flag"
      description={`${flag.slug} stops being served and its rules can no longer be changed. A test that runs on it must be stopped first.`}
      scope="overlay:ab-flag-archive"
      error={problem}
      submitLabel="Archive flag"
      pending={archive.isPending}
      onSubmit={() => {
        setProblem(undefined);
        archive.mutate();
      }}
      onClose={onClose}
    >
      <p className="text-fg-2">Archive {flag.key}?</p>
    </AbDialog>
  );
}
