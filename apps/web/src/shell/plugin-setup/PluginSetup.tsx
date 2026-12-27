import { unwrap } from '@wrapt/api-client/query';
import { useRouter } from '@tanstack/react-router';
import { Component, Suspense, useCallback, useRef, type ReactNode } from 'react';
import { notify } from '@/data/notify';
import { refreshProjects } from '../projects/queries';
import { useShellServices } from '../services';
import type { ModuleSetupOutcome } from '../sdk/manifest';
import type { PendingSetup } from './pending';
import { passSetup } from './use-pending-setup';

/** Steps that cannot be drawn never stand between a person and the module. */
class StepsBoundary extends Component<
  { children: ReactNode; onFailed: () => void },
  { failed: boolean }
> {
  override state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  override componentDidCatch() {
    this.props.onFailed();
  }

  override render() {
    return this.state.failed ? null : this.props.children;
  }
}

/**
 * Runs a module's setup in place of its screen: loads the module's own steps, records how they
 * ended and opens the module. Nobody is kept out of a module by its setup: when the record cannot
 * be written, a skipped or unneeded setup still opens it, and it is offered again next time.
 */
export function PluginSetup({ pending }: { pending: PendingSetup }) {
  const { api } = useShellServices();
  const router = useRouter();
  const { manifest, spec, project, again } = pending;
  const recorded = project.modules.find((m) => m.id === manifest.id)?.setup;
  // The steps may report the end twice (a double click, an effect that runs twice).
  const ended = useRef(false);

  const open = useCallback(() => {
    passSetup(project.id, manifest.id);
    if (again) {
      void router.navigate({
        to: '.',
        search: (previous: Record<string, unknown>) => ({ ...previous, setup: undefined }),
        replace: true,
      } as never);
    }
  }, [again, manifest.id, project.id, router]);

  const record = useCallback(
    async (outcome: ModuleSetupOutcome) => {
      unwrap(
        await api.request('POST', '/api/v1/projects/{slug}/modules/{module}:finishSetup', {
          pathParams: { slug: project.slug, module: manifest.id },
          body: { outcome },
        }),
      );
    },
    [api, manifest.id, project.slug],
  );

  const onEnd = useCallback(
    async (outcome: ModuleSetupOutcome) => {
      if (ended.current) return;
      ended.current = true;
      // Closing it from the settings changes nothing that was recorded before.
      if (!(outcome === 'skipped' && recorded !== undefined)) {
        try {
          await record(outcome);
        } catch (error) {
          if (outcome === 'done') {
            ended.current = false;
            throw error;
          }
          notify({ title: 'Not saved, so the questions come back next time' });
        }
      }
      open();
      void refreshProjects(api).catch(() => undefined);
    },
    [api, open, record, recorded],
  );

  const onNotNeeded = useCallback(
    (reason: 'in_use' | 'unknown') => {
      if (ended.current) return;
      ended.current = true;
      open();
      if (reason === 'unknown') return;
      record('done')
        .then(() => refreshProjects(api))
        .catch(() => undefined);
    },
    [api, open, record],
  );

  const Setup = spec.Setup;
  return (
    <StepsBoundary
      onFailed={() => {
        onNotNeeded('unknown');
      }}
    >
      <Suspense fallback={null}>
        <Setup again={again} project={project.slug} onEnd={onEnd} onNotNeeded={onNotNeeded} />
      </Suspense>
    </StepsBoundary>
  );
}
