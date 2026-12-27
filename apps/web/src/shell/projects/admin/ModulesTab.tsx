import { Switch } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { useWriteState } from '@/data/write-guard';
import type { WorkspaceProject } from '../api';
import { MODULE_COUNT, PROJECT_MODULES, moduleLabel } from './labels';
import { modulesQuery, refreshProjectData } from './queries';
import { setModuleEnabled } from './requests';
import { ErrorLine, Panel } from './ui';
import { useProjectWrite } from './use-write';

/**
 * The Modules tab (`mockup` `prjModules`): one switch per module calling `:enable` or `:disable`.
 * A module that is off leaves the nav and its API; its data is kept. The switch shows the
 * server's state: it moves after the answer, and the nav follows through the refreshed bootstrap.
 */
export function ModulesTab({ project, canEdit }: { project: WorkspaceProject; canEdit: boolean }) {
  const { api } = useShellServices();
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
  const known = new Set(PROJECT_MODULES.map((m) => m.id));
  const rows = [
    ...PROJECT_MODULES,
    ...modules.data.items
      .filter((m) => !known.has(m.module))
      .map((m) => ({ id: m.module, label: moduleLabel(m.module), description: '' })),
  ];
  const on = rows.filter((row) => state.get(row.id) !== false).length;
  return (
    <Panel
      title="Modules"
      aside={`${String(on)} of ${String(MODULE_COUNT)} on. A module that is off leaves the nav and its API; its data is kept.`}
    >
      <div className="px-3.5 pb-2">
        {rows.map((row) => {
          const enabled = state.get(row.id) !== false;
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
