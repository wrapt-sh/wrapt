import type { AllowedFor, RunnerProfile, RunnerServerRef } from '@wrapt/api-client/platform';
import { Input, Textarea } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Info } from 'lucide-react';
import { useId, useState } from 'react';
import { toApiError } from '@wrapt/api-client/query';
import { notify, useStepUp } from '@/shell/sdk';
import { refreshThreads } from '../context/write';
import { problemReason } from '../errors';
import { fieldErrors } from '../form-errors';
import { Field, Shell } from './DialogParts';
import { runnerServerQuery, serverDestroyCheckQuery } from './queries';
import { createRunner, drainRunner, patchRunner, unpairRunner } from './requests';
import { runnerRefusal } from './runner-copy';
import {
  ALLOWED_MODES,
  editPatch,
  missingForKind,
  parseSettings,
  validReference,
  referenceSetting,
  settingsText,
  entriesOf,
  pointersTo,
  profileState,
  threadsRunning,
} from './runner-format';
import { Note } from './RunnerParts';
import { serverSubtitle } from './ServerSection';
import { useRunnerWrite } from './runner-write';

const SELECT_CLASS =
  'h-control w-full min-w-0 rounded-sm border border-line-control bg-surface px-2 text-md text-fg disabled:opacity-50';

const NAME = /^[a-z][a-z0-9-]{0,39}$/;

type Kind = 'docker' | 'k8s';

const refSetting = (kind: Kind): string => referenceSetting(kind);

/**
 * New runner (mockup `MODALS.runner`; "Advanced" when opened from Add a machine): a name, a kind and, optionally, the reference to its
 * secret. The profile is created disabled. The reference is a name (`env:NAME`, `file:NAME` or `store:NAME`),
 * never the value.
 */
export function NewRunnerDialog({
  onClose,
  onCreated,
  onBack,
}: {
  onClose: () => void;
  onCreated: (runner: RunnerProfile) => void;
  /**
   * Set when the form is the Advanced choice of Add a machine: it is then titled "Advanced", says
   * what it is for, and has a Back button to the choices.
   */
  onBack?: (() => void) | undefined;
}) {
  const ids = useId();
  const [name, setName] = useState('');
  const [kind, setKind] = useState<Kind>('docker');
  const [settings, setSettings] = useState('');
  const [reference, setReference] = useState('');
  const [errors, setErrors] = useState<Record<string, string | undefined>>({});
  const [failure, setFailure] = useState<string | null>(null);
  const parsedSettings = parseSettings(settings);
  const create = useRunnerWrite(
    (config: Record<string, string | number>) =>
      createRunner({
        name: name.trim(),
        kind,
        ...(Object.keys(config).length > 0 ? { config } : {}),
        ...(reference.trim() ? { secret_refs: { [refSetting(kind)]: reference.trim() } } : {}),
      }),
    (created) => {
      notify({ title: `${created.name} is created, disabled` });
      onCreated(created);
    },
  );
  const submit = () => {
    setErrors({});
    setFailure(null);
    if (!NAME.test(name.trim())) {
      setFailure('Use lowercase letters, digits and dashes, starting with a letter (up to 40).');
      return;
    }
    if (reference.trim() !== '' && !validReference(reference.trim())) {
      setFailure(
        'Give a reference name such as env:NAME, file:NAME or store:NAME, not a secret value.',
      );
      return;
    }
    if ('bad' in parsedSettings) {
      setFailure(`“${parsedSettings.bad}” is not key=value.`);
      return;
    }
    const missing = missingForKind(kind, parsedSettings.settings, reference.trim());
    if (missing !== null) {
      setFailure(missing);
      return;
    }
    create.mutate(parsedSettings.settings, {
      onError: (error) => {
        const fields = fieldErrors(error);
        const secret = Object.entries(fields).find(([key]) => key.startsWith('secret_refs'))?.[1];
        const config = Object.entries(fields).find(([key]) => key.startsWith('config'))?.[1];
        setErrors({ name: fields['name'], reference: secret, config });
        if (fields['name'] === undefined && secret === undefined && config === undefined)
          setFailure(runnerRefusal(error, 'Could not create the runner.'));
      },
    });
  };
  return (
    <Shell
      title={onBack ? 'Advanced' : 'New runner'}
      description={
        onBack
          ? 'Your own Docker host or Kubernetes cluster. Created disabled. Enable it when it is ready.'
          : 'Created disabled. Enable it when it is ready.'
      }
      back={onBack}
      onClose={onClose}
      onSubmit={submit}
      submit="Create runner"
      busy={create.isPending}
      error={failure}
    >
      <Field label="Name" htmlFor={`${ids}-name`} error={errors['name']}>
        <Input
          id={`${ids}-name`}
          className="font-mono"
          value={name}
          autoComplete="off"
          spellCheck={false}
          placeholder="k8s-eu"
          aria-invalid={errors['name'] !== undefined}
          onChange={(e) => {
            setName(e.target.value);
          }}
        />
      </Field>
      <Field label="Kind" htmlFor={`${ids}-kind`}>
        <select
          id={`${ids}-kind`}
          className={SELECT_CLASS}
          value={kind}
          onChange={(e) => {
            setKind(e.target.value === 'k8s' ? 'k8s' : 'docker');
          }}
        >
          <option value="docker">Docker</option>
          <option value="k8s">Kubernetes</option>
        </select>
      </Field>
      <Field
        label="Settings"
        htmlFor={`${ids}-config`}
        error={errors['config']}
        hint="One key=value per line: image_stable for Kubernetes, host or socket for Docker."
      >
        <Textarea
          id={`${ids}-config`}
          className="font-mono"
          rows={4}
          spellCheck={false}
          value={settings}
          placeholder={
            kind === 'k8s'
              ? 'image_stable=registry.example/threads:1'
              : 'socket=/var/run/docker.sock'
          }
          onChange={(e) => {
            setSettings(e.target.value);
          }}
        />
      </Field>
      <Field
        label="Secret reference"
        htmlFor={`${ids}-ref`}
        error={errors['reference']}
        hint="A name, never the value: env:NAME, file:NAME or store:NAME (set its value in the runner’s Secrets)."
      >
        <Input
          id={`${ids}-ref`}
          className="font-mono"
          value={reference}
          autoComplete="off"
          spellCheck={false}
          placeholder="file:k8s-eu.kubeconfig"
          aria-invalid={errors['reference'] !== undefined}
          onChange={(e) => {
            setReference(e.target.value);
          }}
        />
      </Field>
    </Shell>
  );
}

/**
 * Edit runner (mockup `MODALS.runneredit`): who may name it, its settings and its secret
 * reference, saved as a merge patch with `If-Match` (the version the screen last read). A change
 * of backend while a sandbox runs on it is refused (`runner_identity_changed`).
 */
export function EditRunnerDialog({
  runner,
  onClose,
}: {
  runner: RunnerProfile;
  onClose: () => void;
}) {
  const ids = useId();
  // The profile the form was filled from: the patch and its `If-Match` are built against it, so a
  // refetch behind the open form never turns an old draft into an overwrite.
  const [base, setBase] = useState(runner);
  const [stale, setStale] = useState(false);
  const refOf = (r: RunnerProfile) =>
    entriesOf(r.secret_refs).find(([key]) => key === referenceSetting(r.kind))?.[1] ?? '';
  const [mode, setMode] = useState<AllowedFor['mode']>(base.allowed_for.mode);
  const [settings, setSettings] = useState(settingsText(base.config));
  const [reference, setReference] = useState(refOf(base));
  const [failure, setFailure] = useState<string | null>(null);
  const [errors, setErrors] = useState<Record<string, string | undefined>>({});
  const save = useRunnerWrite(
    (patch: ReturnType<typeof editPatch>) => patchRunner(base, patch),
    () => {
      notify({ title: `${runner.name} is saved` });
      onClose();
    },
  );
  const submit = () => {
    setFailure(null);
    setErrors({});
    if (stale) {
      // Reload: the form starts again from the profile as it is now.
      setBase(runner);
      setMode(runner.allowed_for.mode);
      setSettings(settingsText(runner.config));
      setReference(refOf(runner));
      setStale(false);
      return;
    }
    const parsed = parseSettings(settings);
    if ('bad' in parsed) {
      setFailure(`“${parsed.bad}” is not key=value.`);
      return;
    }
    if (reference.trim() !== '' && !validReference(reference.trim())) {
      setFailure(
        'Give a reference name such as env:NAME, file:NAME or store:NAME, not a secret value.',
      );
      return;
    }
    const patch = editPatch(base, {
      settings: parsed.settings,
      reference: reference.trim(),
      mode,
    });
    if (Object.keys(patch).length === 0) {
      onClose();
      return;
    }
    save.mutate(patch, {
      onError: (error) => {
        if (toApiError(error).kind === 'version_conflict') {
          refreshThreads();
          setStale(true);
          setFailure('This runner changed; reload it to see the new values');
          return;
        }
        const fields = fieldErrors(error);
        const config = Object.entries(fields).find(([key]) => key.startsWith('config'))?.[1];
        const secret = Object.entries(fields).find(([key]) => key.startsWith('secret_refs'))?.[1];
        setErrors({ config, reference: secret });
        if (config === undefined && secret === undefined)
          setFailure(runnerRefusal(error, 'Could not save the runner.'));
      },
    });
  };
  return (
    <Shell
      title={`Edit ${runner.name}`}
      description="The backend of a runner cannot change while a thread is running on it."
      onClose={onClose}
      onSubmit={submit}
      submit={stale ? 'Reload' : 'Save'}
      busy={save.isPending}
      error={failure}
    >
      <Field label="Allowed for" htmlFor={`${ids}-allowed`}>
        <select
          id={`${ids}-allowed`}
          className={SELECT_CLASS}
          value={mode}
          onChange={(e) => {
            const next = ALLOWED_MODES.find(([value]) => value === e.target.value);
            if (next) setMode(next[0]);
          }}
        >
          {ALLOWED_MODES.map(([value, label]) => (
            <option key={value} value={value}>
              {label}
            </option>
          ))}
        </select>
      </Field>
      <Field
        label="Settings"
        htmlFor={`${ids}-config`}
        error={errors['config']}
        hint="One key=value per line. Remove a line to remove the setting."
      >
        <Textarea
          id={`${ids}-config`}
          className="font-mono"
          rows={4}
          spellCheck={false}
          value={settings}
          placeholder="namespace=wrapt-threads"
          onChange={(e) => {
            setSettings(e.target.value);
          }}
        />
      </Field>
      <Field
        label="Secret reference"
        htmlFor={`${ids}-ref`}
        error={errors['reference']}
        hint="A name, never the value: env:NAME, file:NAME or store:NAME (set its value in the runner’s Secrets)."
      >
        <Input
          id={`${ids}-ref`}
          className="font-mono"
          value={reference}
          autoComplete="off"
          spellCheck={false}
          placeholder={runner.kind === 'k8s' ? 'file:k8s-eu.kubeconfig' : 'env:DOCKER_HOST'}
          onChange={(e) => {
            setReference(e.target.value);
          }}
        />
      </Field>
    </Shell>
  );
}

/**
 * Drain (mockup `MODALS.runnerdrain`, plan D5): says what draining does, then `:drain`. It needs a
 * recent sign-in, so a stale session shows the prompt here and nothing is changed.
 */
export function DrainRunnerDialog({
  runner,
  onClose,
}: {
  runner: RunnerProfile;
  onClose: () => void;
}) {
  const stepUp = useStepUp();
  const [failure, setFailure] = useState<string | null>(null);
  const drain = useRunnerWrite(
    () => drainRunner(runner.name),
    () => {
      notify({ title: `${runner.name} is draining. New threads cannot choose it.` });
      onClose();
    },
  );
  const submit = () => {
    setFailure(null);
    stepUp.dismiss();
    drain.mutate(undefined, {
      onError: (error) => {
        if (stepUp.handle(error)) return;
        setFailure(runnerRefusal(error, 'Could not drain the runner.'));
      },
    });
  };
  return (
    <Shell
      title={`Drain ${runner.name}?`}
      description={`${String(runner.running)} running`}
      onClose={onClose}
      onSubmit={submit}
      submit="Drain runner"
      busy={drain.isPending}
      error={failure}
    >
      <Note icon={Info}>
        <b>New threads cannot choose it.</b> Threads running on it finish, and suspended ones resume
        here. A default that names it stops starting threads until you change the default. You can
        stop draining at any time.
      </Note>
      {stepUp.prompt}
    </Shell>
  );
}

/**
 * Unpair (mockup `MODALS.runnerunpair`, plan D8): retires the runner for good. While threads run
 * on it the dialog only says to drain first and offers no button; otherwise it names what still
 * points at the runner and asks. A refusal that the list had not shown yet (`runner_in_use`,
 * `runner_managed`, `runner_retired`) stays in the dialog in plain words.
 */
function UnpairForm({
  runner,
  onClose,
  onServerInUse,
  refusal = null,
}: {
  runner: RunnerProfile;
  onClose: () => void;
  /** The server answered `server_in_use`: it still holds work of this runner. */
  onServerInUse: () => void;
  /**
   * The runner's server still holds work (cloud runners): the dialog says so instead of asking,
   * and opens Destroy server. It is the same dialog, so the switch does not reopen it.
   */
  refusal?: { subtitle?: string | undefined; onOpenDestroy: () => void } | null;
}) {
  const stepUp = useStepUp();
  const [failure, setFailure] = useState<string | null>(null);
  const unpair = useRunnerWrite(
    () => unpairRunner(runner.name),
    () => {
      notify({ title: `${runner.name} is unpaired` });
      onClose();
    },
  );
  const running = runner.running;
  const draining = profileState(runner) === 'draining';
  const pointers = pointersTo(runner);
  const submit = () => {
    setFailure(null);
    stepUp.dismiss();
    unpair.mutate(undefined, {
      onError: (error) => {
        if (stepUp.handle(error)) return;
        // The server counts what it holds best: the refusal view replaces this dialog.
        if (problemReason(error) === 'server_in_use') {
          onServerInUse();
          return;
        }
        setFailure(runnerRefusal(error, 'Could not unpair the runner.'));
      },
    });
  };
  if (refusal !== null)
    return (
      <Shell
        title={`Unpair ${runner.name}?`}
        {...(refusal.subtitle === undefined ? {} : { description: refusal.subtitle })}
        onClose={onClose}
        onSubmit={refusal.onOpenDestroy}
        submit="Open Destroy server"
        cancel="Close"
        busy={false}
        error={null}
      >
        <Note icon={Info} warn>
          <b>This runner’s server still holds work.</b> Purge it from Destroy server, or end the
          threads first.
        </Note>
      </Shell>
    );
  return (
    <Shell
      title={`Unpair ${runner.name}?`}
      description="The runner is retired for good and its account is signed out. This cannot be undone."
      onClose={onClose}
      onSubmit={submit}
      submit={running > 0 ? null : 'Unpair runner'}
      cancel={running > 0 ? 'Close' : 'Cancel'}
      danger
      busy={unpair.isPending}
      error={failure}
    >
      {running > 0 ? (
        <Note icon={Info} alert warn>
          <b>
            {draining
              ? `${String(running)} ${running === 1 ? 'thread is' : 'threads are'} still running.`
              : `Drain it first: ${threadsRunning(running)}.`}
          </b>{' '}
          {draining
            ? 'Unpair it when they finish.'
            : 'Draining lets them finish before you unpair.'}
        </Note>
      ) : null}
      <div className="flex flex-col gap-1.5">
        <span className="text-sm font-medium">What still points at it</span>
        {pointers.length > 0 ? (
          <>
            <ul className="m-0 flex list-disc flex-col gap-1 pl-4.5 text-[13px]">
              {pointers.map((line) => (
                <li key={line}>{line}</li>
              ))}
            </ul>
            <span className="text-xs text-fg-3">
              They stay set and refuse new threads until you choose another runner.
            </span>
          </>
        ) : (
          <span className="text-[12.5px] text-fg-3">
            Nothing points at it: it is not the instance default or a project default.
          </span>
        )}
        <span className="text-xs text-fg-3">
          Suspended threads that were running on it cannot resume. Their owners can continue them on
          another runner.
        </span>
      </div>
      {stepUp.prompt}
    </Shell>
  );
}

/** A server that can still hold work (cloud runners): not one that is going away or gone. */
const LIVE_SERVER = ['requested', 'creating', 'running', 'gone'];

/**
 * Unpair for a runner whose server Wrapt created (OV4d; mockup `MODALS.runnerunpair` wrapper): while
 * the server holds work of this runner, the dialog says to purge it from Destroy server or end the
 * threads first, and opens Destroy server. Otherwise, and for every other runner, it is the
 * unpair dialog above.
 */
export function UnpairRunnerDialog({
  runner,
  onClose,
  server,
  onOpenDestroy,
}: {
  runner: RunnerProfile;
  onClose: () => void;
  server?: RunnerServerRef | null | undefined;
  /** Opens Destroy server for the runner's server. */
  onOpenDestroy?: (() => void) | undefined;
}) {
  const live = server != null && LIVE_SERVER.includes(server.state);
  const id = server?.id ?? '';
  const check = useQuery({ ...serverDestroyCheckQuery(id), enabled: live });
  const detail = useQuery({ ...runnerServerQuery(id), enabled: live });
  const [refused, setRefused] = useState(false);
  const held =
    check.data?.profiles.some(
      (p) => p.name === runner.name && (p.remaining.length > 0 || p.hidden.length > 0),
    ) === true;
  return (
    <UnpairForm
      runner={runner}
      onClose={onClose}
      onServerInUse={() => {
        setRefused(true);
      }}
      refusal={
        live && (held || refused)
          ? {
              subtitle: detail.data ? serverSubtitle(detail.data) : undefined,
              onOpenDestroy: () => {
                onOpenDestroy?.();
              },
            }
          : null
      }
    />
  );
}
