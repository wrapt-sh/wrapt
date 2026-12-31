import { unwrap } from '@wrapt/api-client/query';
import { useRouter, useRouterState } from '@tanstack/react-router';
import { Fragment, lazy, Suspense, useState, type ReactNode } from 'react';
import { PluginNotLoadedRoute } from '@/shell/plugin-host/PluginNotLoaded';
import { MissingPlugin } from '@/shell/plugin-host/MissingPlugin';
import { useAddedPlugins } from '@/shell/plugin-host/use-added-plugins';
import { missingPluginAt } from '@/shell/plugins/missing';
import { NotAvailableRoute } from '@/shell/plugins/NotAvailable';
import { isPluginEnabled, pluginOf, usePluginStates } from '@/shell/plugins/use-plugin-states';
import { usePendingSetup } from '@/shell/plugin-setup/use-pending-setup';
import { useShellServices } from '@/shell/services';
import { useProjectGate, useProjects, useProjectsState } from './current';
import { refreshProjects } from './queries';
import { ArchivedBanner, ModuleOff, NoAccess } from './states';

// Its own chunk: the setup brings styles that no other screen needs.
const PluginSetup = lazy(() =>
  import('@/shell/plugin-setup/PluginSetup').then((m) => ({ default: m.PluginSetup })),
);

/**
 * Wraps the routed outlet of the app frame (plan D3). On a project-scoped path (Home or a module's
 * base path) it shows the project's state instead of, or above, the screen: no access, the
 * module is off, or the archived banner over a read-only screen. A module of a plugin that is not
 * enabled shows "not available" first (PL2), and a module that nobody set up yet in the project
 * shows its setup to the people who may answer it (PRD-15 section 5.5). Shell paths (Inbox, Settings,
 * Admin, search) pass through, and so does every path while projects are not enabled.
 */
export function ProjectGate({ children }: { children: ReactNode }) {
  const { registry, pluginProblems } = useShellServices();
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  const segment = `/${pathname.split('/')[1] ?? ''}`;
  const manifest = registry.modules.find((m) => m.basePath === segment);
  const gate = useProjectGate(manifest?.id);
  const pluginStates = usePluginStates();
  const { enabled, committedSlug } = useProjectsState();
  const pendingSetup = usePendingSetup();
  const scoped = pathname === '/' || manifest !== undefined;
  useAddedPlugins();
  const missing = missingPluginAt(pathname, registry);
  if (missing) return <MissingPlugin plugin={missing} />;
  if (!scoped) return <>{children}</>;
  // A module of a plugin that is not enabled (PL2): the server answers 404 `plugin_unavailable`;
  // the screen says so by the module's name instead of drawing an empty module.
  if (manifest && !isPluginEnabled(pluginStates, pluginOf(manifest))) {
    return <NotAvailableRoute moduleLabel={manifest.label} />;
  }
  // An installed plugin whose screens did not load: its module here is only a stand-in.
  const problem = manifest && pluginProblems?.get(pluginOf(manifest));
  if (problem) return <PluginNotLoadedRoute problem={problem} />;
  switch (gate.kind) {
    case 'ok':
      // Keyed by the project while projects are on, so a module screen remounts when the project
      // changes and keeps no component state of the previous one. A constant key while off.
      return (
        <Fragment key={enabled ? (committedSlug ?? '') : ''}>
          {pendingSetup === null ? (
            children
          ) : (
            <Suspense fallback={null}>
              <PluginSetup key={pendingSetup.manifest.id} pending={pendingSetup} />
            </Suspense>
          )}
        </Fragment>
      );
    case 'no_access':
      return <NoAccessGate slug={gate.slug} />;
    case 'module_off':
      return (
        <ModuleOffGate
          slug={gate.project.slug}
          projectName={gate.project.name}
          canTurnOn={gate.project.role === 'admin'}
          moduleId={gate.module}
          moduleLabel={manifest?.label ?? gate.module}
        />
      );
    case 'archived': {
      // `prj-ro` is the mockup's read-only wrapper: Home's page grows through it (home.css).
      const threads = manifest?.id === 'threads';
      return (
        <>
          <ArchivedBanner
            projectName={gate.project.name}
            variant={threads ? 'threads' : 'readonly'}
          />
          {threads ? (
            children
          ) : (
            <div inert className="prj-ro opacity-80">
              {children}
            </div>
          )}
        </>
      );
    }
  }
}

function NoAccessGate({ slug }: { slug: string }) {
  const router = useRouter();
  const first = useFirstProject();
  return (
    <NoAccess
      projectName={slug}
      {...(first
        ? {
            goTo: {
              name: first.name,
              onGo: () => {
                router.history.push(`/${first.slug}`);
              },
            },
          }
        : {})}
    />
  );
}

function useFirstProject(): { slug: string; name: string } | undefined {
  const { projects } = useProjects();
  return projects[0];
}

function ModuleOffGate({
  slug,
  projectName,
  canTurnOn,
  moduleId,
  moduleLabel,
}: {
  slug: string;
  projectName: string;
  canTurnOn: boolean;
  moduleId: string;
  moduleLabel: string;
}) {
  const { api } = useShellServices();
  const router = useRouter();
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  async function turnOn() {
    setPending(true);
    setFailure(null);
    try {
      unwrap(
        await api.request('POST', '/api/v1/projects/{slug}/modules/{module}:enable', {
          pathParams: { slug, module: moduleId },
        }),
      );
      await refreshProjects(api);
    } catch (error) {
      setFailure(error instanceof Error ? error.message : `Could not turn on ${moduleLabel}.`);
    } finally {
      setPending(false);
    }
  }
  return (
    <>
      {failure !== null && (
        <p role="alert" className="mx-auto mt-6 max-w-[460px] text-center text-md text-bad-ink">
          {failure}
        </p>
      )}
      <ModuleOff
        moduleLabel={moduleLabel}
        projectName={projectName}
        canTurnOn={canTurnOn}
        pending={pending}
        onTurnOn={() => {
          void turnOn();
        }}
        onGoHome={() => {
          router.history.push(`/${slug}`);
        }}
      />
    </>
  );
}
