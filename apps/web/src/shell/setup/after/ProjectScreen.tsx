import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import type { PlatformApi } from '@/data/api';
import { invalidateQueries } from '@/data/bound-queries';
import { guardedMutationFn } from '@/data/write-guard';
import { isStepUpRequired, StepUpPrompt } from '@/shell/auth/StepUp';
import { missingSteps } from '@/shell/onboarding/api';
import { createProject, patchProject, projectErrorMessage } from '@/shell/projects/admin/requests';
import { slugFromName } from '@/shell/projects/admin/validate';
import type { ProjectList } from '@/shell/projects/api';
import { projectsListQuery, refreshProjects } from '@/shell/projects/queries';
import { useShellServices } from '@/shell/services';
import { writeErrorMessage } from '@/shell/states/write-error';
import { completeSetup, completeSetupStep, fetchInstance } from '../api';
import { Glyph } from '../look/art';
import { Field, Head, Line, Problem, Soft } from '../look/parts';
import { Nav } from '../look/Shell';
import { changeDemo } from '../panel-api';
import { hasSamples, setupDemoQuery } from '../panel-queries';
import type { Use } from '../plan/plan';
import { setupStepsQuery } from '../queries';
import { SETUP_PATH } from '../state';
import { ProjectRepositories, useBoundRepos } from './ProjectRepositories';

/** A failure this screen explains, with the server steps that setup still waits for. */
class ProjectFailure extends Error {
  readonly stepUp: boolean;
  readonly missing: readonly string[];
  constructor(message: string, cause: unknown, missing: readonly string[] = []) {
    super(message, { cause });
    this.name = 'ProjectFailure';
    this.stepUp = isStepUpRequired(cause);
    this.missing = missing;
  }
}

const label = (module: string) => `${module.charAt(0).toUpperCase()}${module.slice(1)}`;

/** The project's name, then the sample data, then `setup:complete`. Each is read before it is written. */
async function save(api: PlatformApi, name: string, sample: boolean | null): Promise<void> {
  try {
    const list = unwrap(await api.request<ProjectList>('GET', '/api/v1/projects'));
    const project = list.items[0]?.project;
    if (project === undefined) {
      await createProject(api, { name, slug: slugFromName(name) || 'main' }, newIdempotencyKey());
    }
    if (project !== undefined && project.name !== name) await patchProject(api, project, { name });
  } catch (error) {
    throw new ProjectFailure(projectErrorMessage(error, 'save the project'), error);
  }
  if (sample !== null) {
    const verb = sample ? 'add' : 'remove';
    let report;
    try {
      report = await changeDemo(api, sample ? 'apply' : 'remove', newIdempotencyKey());
    } catch (error) {
      throw new ProjectFailure(writeErrorMessage(error, `${verb} the sample data`), error);
    }
    const bad = report.modules.filter((module) => module.error !== null);
    if (bad.length > 0) {
      const reasons = bad.map((m) => `${label(m.module)}: ${m.error ?? ''}`).join(' ');
      throw new ProjectFailure(`Not all sample data could be changed. ${reasons}`, null);
    }
  }
  try {
    const instance = unwrap(await fetchInstance(api));
    if (instance.setup_state !== 'complete') await completeSetup(api, newIdempotencyKey());
  } catch (error) {
    const missing = missingSteps(error);
    throw missing === undefined
      ? new ProjectFailure(writeErrorMessage(error, 'finish setup'), error)
      : new ProjectFailure('Setup cannot finish yet: this Wrapt asks for more.', error, missing);
  }
}

export interface ProjectScreenProps {
  /** `null` for a Wrapt that recorded no use. */
  use: Use | null;
  /** A name typed before the page was left. */
  typed: string | null;
  onTyped: (name: string) => void;
  /** The name is saved and setup is complete. */
  onDone: () => void;
}

/**
 * "Your first project" (plan D5): the project exists already, this names it and adds
 * repositories. There is no way past it without a name, and setup stays pending until Continue.
 */
export function ProjectScreen({ use, typed, onTyped, onDone }: ProjectScreenProps) {
  const { api, setup } = useShellServices();
  const list = useQuery(projectsListQuery(api));
  const demo = useQuery({ ...setupDemoQuery(api), enabled: use !== 'solo', retry: false });
  const [draft, setDraft] = useState(typed);
  const [wanted, setWanted] = useState<boolean | null>(null);

  const project = list.data?.items[0]?.project;
  const name = draft ?? project?.name ?? '';
  // The samples belong to plugins: a Wrapt without any has none to offer.
  const offersSample = use !== 'solo' && (!demo.data || hasSamples(demo.data));
  const held = demo.data?.modules.some((module) => module.tagged > 0) ?? false;
  const sample = wanted ?? held;
  const repos = useBoundRepos(project?.slug);

  const finish = useMutation({
    mutationFn: guardedMutationFn(() =>
      save(api, name.trim(), demo.data === undefined || sample === held ? null : sample),
    ),
    retry: false,
    onSuccess: () => {
      setup?.complete();
      void refreshProjects(api).catch(() => undefined); // The switcher catches up on the next load.
      onDone();
    },
    onSettled: () => {
      void invalidateQueries({ queryKey: projectsListQuery(api).queryKey });
      void invalidateQueries({ queryKey: setupDemoQuery(api).queryKey });
    },
  });
  const failure = finish.error;
  const missing = failure instanceof ProjectFailure ? failure.missing : [];

  if (list.isPending) {
    return (
      <p role="status" className="ob3-note">
        Loading your project…
      </p>
    );
  }
  if (list.isError) {
    return (
      <>
        <Head title="Your first project" />
        <Line tone="bad">Your project could not be loaded.</Line>
        <Nav
          next="Try again"
          onNext={() => {
            void list.refetch();
          }}
        />
      </>
    );
  }
  return (
    <form
      noValidate
      className="contents"
      onSubmit={(event) => {
        event.preventDefault();
        if (name.trim() !== '' && !finish.isPending) finish.mutate();
      }}
    >
      <Head title="Your first project">Wrapt is ready. Everything you do lives in a project.</Head>
      <div className="ob3-panel wide">
        <Field
          id="setup-project-name"
          label="Name"
          className="row"
          value={name}
          required
          onValue={(value) => {
            setDraft(value);
            onTyped(value);
          }}
        />
        {project === undefined ? null : (
          <div className="ob3-pg top">
            <div className="ob3-lab" id="setup-project-repos">
              Repositories<span className="faint">Optional</span>
            </div>
            <ProjectRepositories slug={project.slug} labelledBy="setup-project-repos" />
          </div>
        )}
        {!offersSample ? null : (
          <div className="ob3-pg">
            <div className="ob3-lab">
              Sample data<span className="faint">Tagged “Sample”</span>
            </div>
            {demo.isError ? (
              <p className="ob3-hint">It could not be read. Add it later in Admin › Instance.</p>
            ) : (
              <div className="ob3-chips one">
                <button
                  type="button"
                  className="ob3-chip"
                  aria-pressed={sample}
                  disabled={demo.isPending || finish.isPending}
                  onClick={() => {
                    setWanted(!sample);
                  }}
                >
                  <span className="ob3-ci">
                    <Glyph name={sample ? 'check' : 'basic'} />
                  </span>
                  <span className="ob3-cl">Add sample tasks and notes</span>
                </button>
              </div>
            )}
          </div>
        )}
      </div>
      <Line
        tone="faint"
        info={
          offersSample
            ? "Add or remove repositories any time in the project's settings. The sample data goes away in one click from Home."
            : "Add or remove repositories any time in the project's settings."
        }
      >
        Agents work on the repositories you add.
      </Line>
      {failure === null ? null : failure instanceof ProjectFailure && failure.stepUp ? (
        <StepUpPrompt returnTo={SETUP_PATH} />
      ) : (
        <Problem>{failure.message}</Problem>
      )}
      {missing.length === 0 ? null : (
        <MissingSteps
          key={missing.join()}
          ids={missing}
          onDone={() => {
            finish.mutate();
          }}
        />
      )}
      <Nav
        next={
          repos > 0
            ? `Continue with ${String(repos)} ${repos === 1 ? 'repository' : 'repositories'}`
            : 'Continue'
        }
        disabled={name.trim() === '' || finish.isPending}
      />
    </form>
  );
}

/**
 * Required steps of a newer server that this build does not know. Every other page leads back
 * here while setup is pending, so they can be ticked off here.
 */
function MissingSteps({ ids, onDone }: { ids: readonly string[]; onDone: () => void }) {
  const { api } = useShellServices();
  const steps = useQuery(setupStepsQuery(api));
  const tick = useMutation({
    mutationFn: guardedMutationFn((id: string) => completeSetupStep(api, id, newIdempotencyKey())),
    retry: false,
  });
  const [left, setLeft] = useState(ids);
  return (
    <div className="ob3-panel">
      <div className="ob3-list">
        {left.map((id) => {
          const step = steps.data?.items.find((item) => item.id === id);
          return (
            <div key={id} className="ob3-lrow">
              <span className="ob3-lt">
                <b>{step?.title ?? id}</b>
                <span>{step?.description ?? 'Wrapt asks for this step.'}</span>
              </span>
              <Soft
                disabled={tick.isPending}
                onClick={() => {
                  tick.mutate(id, {
                    onSuccess: () => {
                      const rest = left.filter((other) => other !== id);
                      setLeft(rest);
                      if (rest.length === 0) onDone();
                    },
                  });
                }}
              >
                Mark as done
              </Soft>
            </div>
          );
        })}
      </div>
      {tick.error === null ? null : isStepUpRequired(tick.error) ? (
        <StepUpPrompt returnTo={SETUP_PATH} />
      ) : (
        <Problem>{writeErrorMessage(tick.error, 'mark the step as done')}</Problem>
      )}
    </div>
  );
}
