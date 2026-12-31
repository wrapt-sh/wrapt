import { Button, Switch } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { mayComplete } from '@/shell/plugin-setup/pending';
import { isPluginEnabled, pluginOf, usePluginStates } from '@/shell/plugins/use-plugin-states';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { useWriteState } from '@/data/write-guard';
import type { WorkspaceProject } from '../api';
import { useProjects } from '../selectors';
import { moduleLabel, projectModules } from './labels';
import { modulesQuery, refreshProjectData } from './queries';
import { setModuleEnabled } from './requests';
import { ErrorLine, Panel } from './ui';
import { useProjectWrite } from './use-write';

/**
 * The Modules tab (`mockup` `prjModules`): one switch per module calling `:enable` or `:disable`.
 * A module that is off leaves the nav and its API; its data is kept. The switch shows the
 * server's state: it moves after the answer, and the nav follows through the refreshed bootstrap.
 * A module with a setup (PRD-15 section 5.5) opens it from here, also after it ended.
 */
export function ModulesTab({ project, canEdit }: { project: WorkspaceProject; canEdit: boolean }) {
  const { api, registry, user } = useShellServices();
  const router = useRouter();
  const projects = useProjects();
  const plugins = usePluginStates();
  const write = useWriteState();
  const modules = useQuery(modulesQuery(api, project.slug));
  const toggle = useProjectWrite(
    'switch the module',
    (v: { module: string; enabled: boolean }) =>
      setModuleEnabled(api, project.slug, v.module, v.enabled),
    () => refreshProjectData(api, { bootstrap: true }),
  );
  if (modules.isPending) return <LoadingState label="Loading modules" />;
  if (modules.isError)
    return (
      <ErrorState
        title="Couldn't load the modules"
        onRetry={() => {
          void modules.refetch();
        }}
      />
    );
  const state = new Map(modules.data.items.map((m) => [m.module, m.enabled]));
  const setups = new Map(modules.data.items.map((m) => [m.module, m.setup]));
  const here = projectModules(registry);
  const known = new Set(here.map((m) => m.id));
  const rows = [
    ...here,
    ...modules.data.items
      .filter((m) => !known.has(m.module))
      .map((m) => ({ id: m.module, label: moduleLabel(m.module), description: '' })),
  ];
  const on = rows.filter((row) => state.get(row.id) !== false).length;
  return (
    <Panel
      title="Modules"
      aside={`${String(on)} of ${String(here.length)} on. A module that is off leaves the nav and its API; its data is kept.`}
    >
      <div className="px-3.5 pb-2">
        {rows.map((row) => {
          const enabled = state.get(row.id) !== false;
          const manifest = registry.modules.find((m) => m.id === row.id);
          const setUp = setups.get(row.id) === undefined ? 'Set up' : 'Set up again';
          const canSetUp =
            enabled &&
            manifest !== undefined &&
            isPluginEnabled(plugins, pluginOf(manifest)) &&
            project.status === 'active' &&
            manifest.setup !== undefined &&
            mayComplete(manifest.setup, user.role, canEdit ? 'admin' : 'member');
          return (
            <div
              key={row.id}
              className="flex items-center justify-between gap-4 border-t border-line py-2.5 first:border-t-0"
            >
              <div className="min-w-0">
                <div className="text-md">{row.label}</div>
                {row.description ? (
                  <div className="text-sm text-fg-3">{row.description}</div>
                ) : null}
              </div>
              <span className="flex items-center gap-2">
                {canSetUp ? (
                  <Button
                    size="sm"
                    aria-label={`${row.label}: ${setUp}`}
                    onClick={() => {
                      const slug = projects.enabled ? `/${project.slug}` : '';
                      router.history.push(`${slug}${manifest.basePath}?setup=1`);
                    }}
                  >
                    {setUp}
                  </Button>
                ) : null}
                <span className="min-w-6.5 text-right text-xs text-fg-3">
                  {enabled ? 'On' : 'Off'}
                </span>
                <Switch
                  aria-label={row.label}
                  checked={enabled}
                  disabled={!canEdit || write.disabled || toggle.pending}
                  onCheckedChange={(next) => {
                    toggle.run({ module: row.id, enabled: next });
                  }}
                />
              </span>
            </div>
          );
        })}
      </div>
      <div className="px-3.5 pb-3">
        <ErrorLine>{toggle.error}</ErrorLine>
      </div>
    </Panel>
  );
}
