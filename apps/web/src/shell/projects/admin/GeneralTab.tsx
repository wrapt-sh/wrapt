import { Button, Input } from '@wrapt/ui';
import { useId, useState } from 'react';
import { notify } from '@/data/notify';
import { useShellServices } from '@/shell/services';
import { WriteGate } from '@/shell/states/WriteGate';
import type { WorkspaceProject } from '../api';
import { refreshProjectData } from './queries';
import { archiveProject, patchProject } from './requests';
import { ErrorLine, Panel, SetRow } from './ui';
import { useProjectWrite } from './use-write';
import { examplePath } from './labels';
import { addressProblem, reservedAddresses } from './validate';

/**
 * The General tab (`mockup` `prjGeneral`; the page remounts it with a new `key` when the version
 * changes, so the drafts always start from the server's answer): name, address, description (saved together by Save
 * changes, `PATCH` with `If-Match` from the version read) and archive or restore (workspace
 * admins only). The currency is not here: it is the CRM's and Campaigns' data, set in Admin → CRM
 * (PRD-14 PRJ-FR-51).
 */
export function GeneralTab({
  project,
  canEdit,
  isWorkspaceAdmin,
}: {
  project: WorkspaceProject;
  canEdit: boolean;
  isWorkspaceAdmin: boolean;
}) {
  const { api, registry } = useShellServices();
  const ids = useId();
  const [name, setName] = useState(project.name);
  const [slug, setSlug] = useState(project.slug);
  const [description, setDescription] = useState(project.description);
  const [problem, setProblem] = useState<string>();
  const archived = project.status === 'archived';
  const reserved = reservedAddresses(registry.modules.map((m) => m.basePath));

  const dirty =
    name.trim() !== project.name || slug !== project.slug || description !== project.description;

  const save = useProjectWrite(
    'save the project',
    (body: { name?: string; slug?: string; description?: string }) =>
      patchProject(api, project, body),
    async () => {
      notify({ title: 'Project saved' });
      await refreshProjectData(api, { bootstrap: true });
    },
  );

  const archive = useProjectWrite(
    archived ? 'restore the project' : 'archive the project',
    () => archiveProject(api, project.slug, !archived),
    () => refreshProjectData(api, { bootstrap: true }),
  );

  const submit = () => {
    const trimmed = name.trim();
    if (trimmed === '') {
      setProblem('Name the project.');
      return;
    }
    const address = addressProblem(slug, reserved);
    if (slug !== project.slug && address !== null) {
      setProblem(address);
      return;
    }
    setProblem(undefined);
    save.run({
      ...(trimmed !== project.name ? { name: trimmed } : {}),
      ...(slug !== project.slug ? { slug } : {}),
      ...(description !== project.description ? { description } : {}),
    });
  };

  return (
    <Panel title="General">
      <form
        className="px-3.5 pb-3"
        onSubmit={(event) => {
          event.preventDefault();
          submit();
        }}
      >
        <SetRow
          label="Name"
          hint="Shown in the switcher and on chips. Renaming keeps the old address working."
          htmlFor={`${ids}-name`}
        >
          <Input
            id={`${ids}-name`}
            className="w-65"
            value={name}
            disabled={!canEdit}
            onChange={(event) => {
              setName(event.target.value);
            }}
          />
        </SetRow>
        <SetRow
          label="Address"
          hint={`Part of every link: ${examplePath(project.slug, registry)}. Old links redirect.`}
          htmlFor={`${ids}-slug`}
        >
          <Input
            id={`${ids}-slug`}
            className="w-65 font-mono"
            value={slug}
            disabled={!canEdit}
            onChange={(event) => {
              setSlug(event.target.value);
            }}
          />
        </SetRow>
        <SetRow label="Description" htmlFor={`${ids}-desc`}>
          <Input
            id={`${ids}-desc`}
            className="w-90"
            value={description}
            disabled={!canEdit}
            onChange={(event) => {
              setDescription(event.target.value);
            }}
          />
        </SetRow>
        {canEdit ? (
          <div className="flex flex-col gap-1.5 border-t border-line py-2.5">
            <div className="flex items-center gap-2">
              <WriteGate>
                {(disabled) => (
                  <Button
                    type="submit"
                    variant="primary"
                    size="sm"
                    disabled={disabled || !dirty || save.pending}
                  >
                    Save changes
                  </Button>
                )}
              </WriteGate>
            </div>
            <ErrorLine>{problem ?? save.error}</ErrorLine>
          </div>
        ) : null}
      </form>
      <div className="px-3.5 pb-3">
        <SetRow
          label={archived ? 'Restore project' : 'Archive project'}
          hint={`${
            archived
              ? 'It returns to the switcher with its data.'
              : 'It leaves the switcher and becomes read-only. Nothing is deleted.'
          } Only workspace admins can do this.`}
        >
          <WriteGate>
            {(disabled) => (
              <Button
                className={archived ? undefined : 'text-bad-ink'}
                disabled={disabled || !isWorkspaceAdmin || archive.pending}
                onClick={() => {
                  archive.run(undefined);
                }}
              >
                {archived ? 'Restore' : 'Archive'}
              </Button>
            )}
          </WriteGate>
        </SetRow>
        <ErrorLine>{archive.error}</ErrorLine>
      </div>
    </Panel>
  );
}
