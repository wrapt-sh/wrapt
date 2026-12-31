import { Button, Input } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Plus, X } from 'lucide-react';
import { useState } from 'react';
import { useWriteState } from '@/data/write-guard';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import type { ProjectResourceBinding, WorkspaceProject } from '../api';
import { moduleIsHere } from '@/shell/plugins/missing';
import { appOf, resourceKinds } from './labels';
import { refreshProjectData, resourcesQuery } from './queries';
import { bindResource, unbindResource } from './requests';
import { ConnNote, ErrorLine, Panel, TAG, TH } from './ui';
import { useProjectWrite } from './use-write';

function Resource({
  binding,
  slug,
  canEdit,
}: {
  binding: ProjectResourceBinding;
  slug: string;
  canEdit: boolean;
}) {
  const { api } = useShellServices();
  const write = useWriteState();
  const remove = useProjectWrite(
    'remove the resource',
    () => unbindResource(api, slug, binding.id),
    () => refreshProjectData(api),
  );
  const shown = binding.label ?? binding.external_id;
  return (
    <span className="inline-flex flex-col gap-0.5">
      <span className={TAG}>
        {shown}
        {canEdit ? (
          <button
            type="button"
            aria-label={`Remove ${shown}`}
            className="inline-flex size-4 items-center justify-center rounded-sm text-fg-3 hover:bg-hover hover:text-fg disabled:opacity-50"
            disabled={write.disabled || remove.pending}
            onClick={() => {
              remove.run(undefined);
            }}
          >
            <X aria-hidden="true" className="size-3" />
          </button>
        ) : null}
      </span>
      <ErrorLine>{remove.error}</ErrorLine>
    </span>
  );
}

function AddResource({ kind, app, slug }: { kind: string; app: string; slug: string }) {
  const { api } = useShellServices();
  const write = useWriteState();
  const [externalId, setExternalId] = useState('');
  const [label, setLabel] = useState('');
  const [problem, setProblem] = useState<string>();
  const add = useProjectWrite(
    'add the resource',
    (v: { externalId: string; label: string }) =>
      bindResource(api, slug, {
        kind,
        external_id: v.externalId,
        ...(v.label === '' ? {} : { label: v.label }),
      }),
    async () => {
      setExternalId('');
      setLabel('');
      await refreshProjectData(api);
    },
  );
  return (
    <form
      className="mt-2 flex flex-wrap items-center gap-1.5"
      onSubmit={(event) => {
        event.preventDefault();
        if (externalId.trim() === '') {
          setProblem('Enter the id of the resource.');
          return;
        }
        setProblem(undefined);
        add.run({ externalId: externalId.trim(), label: label.trim() });
      }}
    >
      <Input
        aria-label={`Resource id for ${app}`}
        placeholder="Provider id"
        className="h-7 w-48 font-mono"
        value={externalId}
        onChange={(event) => {
          setExternalId(event.target.value);
        }}
      />
      <Input
        aria-label={`Label for ${app}`}
        placeholder="Label (optional)"
        className="h-7 w-40"
        value={label}
        onChange={(event) => {
          setLabel(event.target.value);
        }}
      />
      <Button
        type="submit"
        size="sm"
        aria-label={`Add ${app} resource`}
        disabled={write.disabled || add.pending}
      >
        <Plus aria-hidden="true" className="size-3" />
        Add
      </Button>
      <ErrorLine>{problem ?? add.error}</ErrorLine>
    </form>
  );
}

/**
 * The Integrations tab (`mockup` `prjIntegrations`): the project's resource bindings grouped by
 * kind. The contract has no discovery endpoints, so a project admin adds a resource by its
 * provider id and a label and removes it again; the server's conflict (a Stripe account belongs to
 * one project only) shows under the row. Repo bindings are listed read-only: they are edited on
 * the Repos tab.
 */
export function IntegrationsTab({
  project,
  canEdit,
}: {
  project: WorkspaceProject;
  canEdit: boolean;
}) {
  const { api, registry } = useShellServices();
  const resources = useQuery(resourcesQuery(api, project.slug));
  if (resources.isPending) return <LoadingState label="Loading integrations" />;
  if (resources.isError)
    return (
      <ErrorState
        title="Couldn't load the integrations"
        onRetry={() => {
          void resources.refetch();
        }}
      />
    );
  const items = resources.data.items;
  const here = resourceKinds(registry).map((k) => k.kind);
  const known = new Set(here);
  const kinds = [
    ...here,
    ...[...new Set(items.map((r) => r.kind))].filter((kind) => !known.has(kind)),
  ];
  return (
    <div className="flex flex-col gap-4">
      <Panel
        title="Integration resources"
        aside="Apps are installed once for the workspace (Admin → Integrations); each project chooses what it uses"
      >
        <div className="overflow-x-auto px-3.5 pb-3.5">
          <table aria-label="Integration resources" className="w-full border-collapse text-md">
            <thead>
              <tr className="border-b border-line text-left text-[11.5px] text-fg-3">
                <th className={TH}>App</th>
                <th className={TH}>Resources used by {project.name}</th>
              </tr>
            </thead>
            <tbody>
              {kinds.map((kind) => {
                const app = appOf(kind);
                const rows = items.filter((r) => r.kind === kind);
                return (
                  <tr key={kind} className="border-b border-line align-top last:border-b-0">
                    <td className="px-2.5 py-2">
                      <div className="font-medium">{app}</div>
                      <div className="font-mono text-[11px] text-fg-3">{kind}</div>
                    </td>
                    <td className="px-2.5 py-2">
                      {rows.length > 0 ? (
                        <span className="flex flex-wrap gap-1.25">
                          {rows.map((binding) =>
                            kind === 'github_repo' ? (
                              <span key={binding.id} className={TAG}>
                                {binding.external_id}
                              </span>
                            ) : (
                              <Resource
                                key={binding.id}
                                binding={binding}
                                slug={project.slug}
                                canEdit={canEdit}
                              />
                            ),
                          )}
                        </span>
                      ) : (
                        <span className="text-fg-3">None</span>
                      )}
                      {kind === 'github_repo' ? (
                        <div className="mt-1 text-[11.5px] text-fg-3">Edit on the Repos tab</div>
                      ) : canEdit ? (
                        <AddResource kind={kind} app={app} slug={project.slug} />
                      ) : null}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </Panel>
      {moduleIsHere('revenue', registry) ? (
        <ConnNote>
          A Stripe account can belong to one project only, so revenue is never counted twice. The
          Default project’s account cannot be chosen here.
        </ConnNote>
      ) : null}
    </div>
  );
}
