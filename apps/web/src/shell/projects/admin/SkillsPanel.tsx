import {
  Button,
  Checkbox,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { ApiError } from '@wrapt/api-client/query';
import { useQuery } from '@tanstack/react-query';
import { useEffect, useState } from 'react';
import { useWriteState } from '@/data/write-guard';
import { useShellServices } from '@/shell/services';
import { ErrorState, LoadingState } from '@/shell/states/States';
import { SKILLSET_LIMIT, type Skillset, type WorkspaceProject } from '../api';
import { refreshProjectData, skillLibraryQuery, skillsetQuery } from './queries';
import { saveSkillset } from './requests';
import { ErrorLine, Panel, TAG } from './ui';
import { useProjectWrite } from './use-write';

/** Why the save was refused, in words (`412`: someone saved first; `403`: read-only). */
const CHANGED = 'The skills changed since you opened them. Reload to see the current list.';

function EditDialog({
  project,
  skillset,
  onClose,
  onReadOnly,
}: {
  project: WorkspaceProject;
  skillset: Skillset;
  onClose: () => void;
  onReadOnly: () => void;
}) {
  const { api } = useShellServices();
  const write = useWriteState();
  const library = useQuery(skillLibraryQuery(api));
  const [ids, setIds] = useState<string[]>(() => skillset.skills.map((k) => k.id));
  const [builtins, setBuiltins] = useState(skillset.include_builtins);
  const save = useProjectWrite(
    'save the skills',
    () =>
      saveSkillset(api, project.slug, skillset.version, {
        skills: ids,
        include_builtins: builtins,
      }),
    async () => {
      await refreshProjectData(api);
      onClose();
    },
  );
  const conflict = save.rawError instanceof ApiError && save.rawError.kind === 'version_conflict';
  // A person who may only read the skills is told so, and the editor goes away.
  const refused = save.rawError instanceof ApiError && save.rawError.kind === 'forbidden';
  useEffect(() => {
    if (refused) onReadOnly();
  }, [refused, onReadOnly]);

  const choices = (library.data ?? []).filter(
    (k): k is typeof k & { id: string } => k.source === 'library' && typeof k.id === 'string',
  );
  const full = ids.length >= SKILLSET_LIMIT;
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && !save.pending) onClose();
      }}
    >
      <DialogContent>
        <form
          noValidate
          onSubmit={(event) => {
            event.preventDefault();
            if (!write.disabled) save.run(undefined);
          }}
        >
          <DialogHeader>
            <DialogTitle>Skills for threads in {project.name}</DialogTitle>
            <DialogDescription>
              Threads in this project start with the ticked skills. Built-in skills are always
              installed; this only lists them in the thread’s instructions.
            </DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-1.5">
            {library.isPending ? <LoadingState label="Loading skills" /> : null}
            {library.isError ? <ErrorLine>Couldn’t load the skills library.</ErrorLine> : null}
            <div role="group" aria-label="Library skills" className="flex flex-col gap-1">
              {choices.map((k) => {
                const on = ids.includes(k.id);
                return (
                  <div key={k.id} className="flex items-center gap-2 py-0.5 text-md">
                    <Checkbox
                      aria-label={k.name}
                      checked={on}
                      disabled={!on && full}
                      onCheckedChange={(next) => {
                        setIds((previous) =>
                          next ? [...previous, k.id] : previous.filter((id) => id !== k.id),
                        );
                      }}
                    />
                    <span aria-hidden="true" className="font-mono font-medium">
                      {k.name}
                    </span>
                    {k.latest_version ? (
                      <span aria-hidden="true" className="text-sm text-fg-3">
                        v{k.latest_version}
                      </span>
                    ) : null}
                  </div>
                );
              })}
            </div>
            {full ? (
              <p className="text-sm text-fg-3">
                A project can hold at most {SKILLSET_LIMIT} skills.
              </p>
            ) : null}
            <div className="mt-1 flex items-center gap-2 border-t border-line pt-2 text-md">
              <Checkbox
                aria-label="List built-in skills on the thread"
                checked={builtins}
                onCheckedChange={setBuiltins}
              />
              <span aria-hidden="true">List built-in skills on the thread</span>
            </div>
            <ErrorLine>{conflict ? CHANGED : save.error}</ErrorLine>
          </DialogBody>
          <DialogFooter>
            {conflict ? (
              <Button
                type="button"
                onClick={() => {
                  void refreshProjectData(api).then(onClose);
                }}
              >
                Reload skills
              </Button>
            ) : null}
            <Button type="button" onClick={onClose} disabled={save.pending}>
              Cancel
            </Button>
            <Button
              type="submit"
              variant="primary"
              disabled={write.disabled || save.pending || conflict}
            >
              Save skills
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

/**
 * The skills panel of the Repos tab (`mockup` `prjRepos`): the library skills threads of the project
 * start with, and whether the built-ins are listed. A project admin edits them in a dialog
 * (`PATCH /threads/skillsets/{project}` with `If-Match`); anyone else, and a person the server
 * answers `403`, sees them read-only.
 */
export function SkillsPanel({ project, canEdit }: { project: WorkspaceProject; canEdit: boolean }) {
  const { api } = useShellServices();
  const skillset = useQuery(skillsetQuery(api, project.slug));
  const [editing, setEditing] = useState(false);
  const [readOnly, setReadOnly] = useState(false);
  const mayEdit = canEdit && !readOnly && project.status === 'active';
  return (
    <Panel
      title="Skills for threads"
      aside="Threads in this project start with these library skills"
    >
      {skillset.isPending ? <LoadingState label="Loading skills" /> : null}
      {skillset.isError ? (
        <ErrorState
          title="Couldn't load the skills"
          onRetry={() => {
            void skillset.refetch();
          }}
        />
      ) : null}
      {skillset.data ? (
        <div className="flex flex-col gap-2 px-3.5 pb-3.5">
          <div className="flex flex-wrap items-center justify-between gap-2">
            {skillset.data.skills.length > 0 ? (
              <ul aria-label="Library skills" className="flex flex-wrap gap-1.5">
                {skillset.data.skills.map((k) => (
                  <li key={k.id} className={TAG}>
                    {k.name}
                  </li>
                ))}
              </ul>
            ) : (
              <span className="text-md text-fg-3">No library skills.</span>
            )}
            {mayEdit ? (
              <Button
                size="sm"
                onClick={() => {
                  setEditing(true);
                }}
              >
                Edit skills
              </Button>
            ) : null}
          </div>
          <p className="text-sm text-fg-3">
            Built-in skills: {skillset.data.include_builtins ? 'included' : 'not included'}
          </p>
          {readOnly ? (
            <p role="status" className="text-sm text-fg-3">
              You can see these skills but not change them. Ask a project admin.
            </p>
          ) : null}
        </div>
      ) : null}
      {editing && skillset.data ? (
        <EditDialog
          project={project}
          skillset={skillset.data}
          onClose={() => {
            setEditing(false);
          }}
          onReadOnly={() => {
            setReadOnly(true);
            setEditing(false);
          }}
        />
      ) : null}
    </Panel>
  );
}
