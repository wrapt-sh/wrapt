import { newIdempotencyKey } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useId, useRef, useState } from 'react';
import { guardedMutationFn } from '@/data/write-guard';
import { useShortcut, useShortcutScope } from '@/shell/keyboard/hooks';
import { useShellServices } from '@/shell/services';
import type { RepoCandidate } from '@/shell/setup/panel-api';
import { WriteGate } from '@/shell/states/WriteGate';
import type { WorkspaceProject } from '../api';
import { moduleLabel } from './labels';
import { useModuleChoices } from './module-choices';
import { NewProjectPills } from './NewProjectPills';
import type { ProjectTab } from './ProjectPage';
import { refreshProjectData, someoneElseQuery } from './queries';
import {
  addMember,
  bindResource,
  createProject,
  projectErrorMessage,
  setModuleEnabled,
} from './requests';
import { ErrorLine } from './ui';
import { addressProblem, reservedAddresses, slugFromName } from './validate';

export interface CreatedProject {
  project: WorkspaceProject;
  /** One line per later step that failed; the project exists whatever they say. */
  notices: string[];
  /** The tab to open: the one where the failed step can be finished. */
  tab: ProjectTab;
}

/**
 * Whether anyone but the signed-in admin is active in Wrapt (`someoneElseQuery`), `undefined`
 * while that is not known yet. With one person (local mode, "Just me, on this computer", or alone
 * on a server) there is nobody to make an admin, so the dialog leaves the admins out (owner,
 * 2026-12-17). A failed read keeps them. Read at each opening: someone may have joined since.
 */
function useSomeoneElse(open: boolean): boolean | undefined {
  const { api, user } = useShellServices();
  const query = useQuery({
    ...someoneElseQuery(api, user.id),
    enabled: open,
    staleTime: 0,
    retry: false,
  });
  return query.isError ? true : query.data;
}

/**
 * New project (`mockup` `MODALS.newproject`), compact like New task: a borderless name and
 * description, then the pills Address, Modules, Repos and, with other people in Wrapt, Admins.
 * There is no currency: CRM and Campaigns own it, and the server's default applies (owner,
 * 2026-12-17). An ordered workflow: `POST /projects`, then `:disable` for each module switched
 * off, a `github_repo` binding for each repository picked, and a member add for each extra admin.
 * A failure of the create stays in the dialog. A failure of a later step keeps the project, opens
 * its page and says which step failed, so it can be finished there (plan T5, M8).
 */
export function NewProjectDialog({
  open,
  onOpenChange,
  onCreated,
}: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onCreated: (created: CreatedProject) => void;
}) {
  const { api, registry, platform } = useShellServices();
  const id = useId();
  const nameInput = useRef<HTMLInputElement>(null);
  const form = useRef<HTMLFormElement>(null);
  const modules = useModuleChoices();
  const someoneElse = useSomeoneElse(open);
  // ⌘↵ (Ctrl+↵) creates, from any field of the window, as in New task.
  useShortcutScope('overlay:projects-new', open);
  useShortcut({
    id: 'projects.new-submit',
    keys: 'mod+enter',
    label: 'Create project',
    group: 'Projects',
    scope: 'overlay:projects-new',
    run: () => form.current?.requestSubmit(),
  });
  const [name, setName] = useState('');
  const [slug, setSlug] = useState('');
  const [slugEdited, setSlugEdited] = useState(false);
  const [description, setDescription] = useState('');
  // Only the switches turned off are kept: a module is on unless it is here as `false`.
  const [mods, setMods] = useState<Record<string, boolean>>({});
  const [repos, setRepos] = useState<RepoCandidate[]>([]);
  const [admins, setAdmins] = useState<string[]>([]);
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  // One key per distinct body: a retry of the same create replays, a changed form is a new create.
  const key = useRef<{ signature: string; value: string } | null>(null);

  const address = slugEdited ? slug : slugFromName(name);
  const reserved = reservedAddresses(registry.modules.map((m) => m.basePath));

  const reset = () => {
    setName('');
    setSlug('');
    setSlugEdited(false);
    setDescription('');
    setMods({});
    setRepos([]);
    setAdmins([]);
    setError(undefined);
    key.current = null;
  };

  const guarded = <R,>(fn: () => Promise<R>): Promise<R> => guardedMutationFn(fn)(undefined);

  const submit = async () => {
    if (busy) return;
    const trimmed = name.trim();
    if (trimmed === '') {
      setError('Name the project.');
      nameInput.current?.focus();
      return;
    }
    const bad = addressProblem(address, reserved);
    if (bad !== null) {
      setError(bad);
      return;
    }
    setError(undefined);
    const body = {
      name: trimmed,
      slug: address,
      ...(description.trim() === '' ? {} : { description: description.trim() }),
    };
    const signature = JSON.stringify(body);
    if (key.current?.signature !== signature)
      key.current = { signature, value: newIdempotencyKey() };
    const idempotencyKey = key.current.value;
    setBusy(true);
    let project: WorkspaceProject;
    try {
      project = await guarded(() => createProject(api, body, idempotencyKey));
    } catch (failure) {
      setError(projectErrorMessage(failure, 'create the project'));
      setBusy(false);
      return;
    }
    const notices: string[] = [];
    let tab: ProjectTab | undefined;
    for (const module of modules.filter((m) => mods[m.id] === false)) {
      try {
        await guarded(() => setModuleEnabled(api, project.slug, module.id, false));
      } catch (failure) {
        tab ??= 'modules';
        notices.push(
          `Turning off ${moduleLabel(module.id)} failed: ${projectErrorMessage(failure, 'switch it off')} Switch it off on the Modules tab.`,
        );
      }
    }
    for (const option of repos) {
      try {
        await guarded(() =>
          bindResource(api, project.slug, {
            kind: 'github_repo',
            external_id: option.repo,
            ...(option.connection_id === null ? {} : { connection_id: option.connection_id }),
            config: { base_branch: option.default_branch ?? 'main' },
          }),
        );
      } catch (failure) {
        tab ??= 'repos';
        notices.push(
          `Adding ${option.repo} failed: ${projectErrorMessage(failure, 'add it')} Add it on the Repos tab.`,
        );
      }
    }
    for (const userId of someoneElse === true ? admins : []) {
      try {
        await guarded(() => addMember(api, project.slug, userId, 'admin'));
      } catch (failure) {
        tab ??= 'members';
        notices.push(
          `Adding an extra admin failed: ${projectErrorMessage(failure, 'add them')} Add them on the Members tab.`,
        );
      }
    }
    try {
      await refreshProjectData(api, { bootstrap: true });
    } catch {
      notices.push(
        'The project was created, but the lists could not be refreshed. Reload the page.',
      );
    } finally {
      setBusy(false);
    }
    reset();
    onOpenChange(false);
    onCreated({ project, notices, tab: tab ?? (repos.length > 0 ? 'repos' : 'general') });
  };

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (busy) return;
        if (!next) reset();
        onOpenChange(next);
      }}
    >
      <DialogContent
        initialFocus={nameInput}
        className="@min-[600px]:w-[min(35rem,calc(100%-2rem))]"
      >
        <DialogHeader className="px-4 pt-3 pr-12">
          <DialogTitle className="text-md font-medium">New project</DialogTitle>
        </DialogHeader>
        <form
          ref={form}
          id={`${id}-form`}
          noValidate
          onSubmit={(event) => {
            event.preventDefault();
            void submit();
          }}
        >
          <DialogBody className="gap-1 px-4 py-3">
            <input
              ref={nameInput}
              id={`${id}-name`}
              maxLength={200}
              aria-label="Name"
              placeholder="Project name"
              autoComplete="off"
              value={name}
              className="h-9 w-full border-0 bg-transparent p-0 text-xl font-semibold text-fg outline-none placeholder:text-fg-3"
              onChange={(event) => {
                setName(event.target.value);
              }}
            />
            <input
              id={`${id}-description`}
              maxLength={2000}
              aria-label="Description"
              placeholder="Add a description…"
              autoComplete="off"
              value={description}
              className="w-full border-0 bg-transparent py-1 text-md text-fg outline-none placeholder:text-fg-3"
              onChange={(event) => {
                setDescription(event.target.value);
              }}
            />
            <DialogDescription className="mb-2 text-xs text-fg-3">
              A project starts empty: nothing is copied from another project.
            </DialogDescription>
            <NewProjectPills
              formId={`${id}-form`}
              address={address}
              onAddress={(next) => {
                setSlug(next);
                setSlugEdited(true);
              }}
              modules={modules}
              enabled={mods}
              onModule={(module, on) => {
                setMods((old) => ({ ...old, [module]: on }));
              }}
              repos={repos}
              onRepos={setRepos}
              admins={someoneElse === true ? { value: admins, onChange: setAdmins } : undefined}
            />
            <div className="mt-1">
              <ErrorLine>{error}</ErrorLine>
            </div>
          </DialogBody>
          <DialogFooter className="items-center justify-end gap-3 px-4 pt-2.5 pb-3">
            <span className="text-xs text-fg-3">{platform === 'mac' ? '⌘↵' : 'Ctrl+↵'}</span>
            <WriteGate>
              {(disabled) => (
                <Button type="submit" variant="primary" disabled={disabled || busy}>
                  {busy ? 'Creating…' : 'Create project'}
                </Button>
              )}
            </WriteGate>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
