import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import type { Skill, SkillFile } from '@wrapt/api-client/platform';
import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Input,
  Textarea,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { FileText, Plus, X } from 'lucide-react';
import { useId, useRef, useState, type SyntheticEvent } from 'react';
import { guardedMutationFn, notify } from '@/shell/sdk';
import { refreshThreads } from '../context/write';
import { errorDetail, problemReason } from '../errors';
import { fieldErrors } from '../form-errors';
import { Field } from './DialogParts';
import { createSkill, importSkill, updateSkill } from './requests';
import { buildSkillMd, kb, readFrontmatter, SKILL_MD, sizeOf, splitSkillMd } from './skill-md';

/*
 * New skill and Edit skill (ADR-0094, mockup `MODALS.skill`): a name (fixed once created), a
 * description and the instructions, which the editor writes into SKILL.md as
 * `---\nname\ndescription\n---\n\nbody`, a list of the other files, and a change note. The folder
 * of a skill is read in the browser (`webkitdirectory`); a zip goes to `POST /skills:import`.
 */

const NAME = /^[a-z0-9]+(-[a-z0-9]+)*$/;
/** The server refuses a zip above this many bytes (decoded). */
const MAX_ZIP = 512 * 1024;

/** The files of a chosen folder: the top folder stripped, junk skipped, UTF-8 text only. */
export async function readFolder(list: readonly File[]): Promise<SkillFile[] | string> {
  const rows = list
    .map((file) => ({ file, rel: file.webkitRelativePath || file.name }))
    .filter(
      ({ rel }) =>
        !rel.split('/').some((s) => s === '.DS_Store' || s === '__MACOSX' || s === '.git'),
    );
  const top = rows[0]?.rel.split('/')[0];
  const wrapped =
    rows.length > 0 && rows.every(({ rel }) => rel.includes('/') && rel.split('/')[0] === top);
  const out: SkillFile[] = [];
  for (const { file, rel } of rows) {
    const path = wrapped ? rel.slice((top?.length ?? 0) + 1) : rel;
    const content = await file.text();
    if (content.includes('�') || content.includes('\0')) return `${path} is not UTF-8 text.`;
    out.push({ path, content, executable: content.startsWith('#!') });
  }
  return out;
}

async function toBase64(file: File): Promise<string> {
  const bytes = new Uint8Array(await file.arrayBuffer());
  let binary = '';
  for (let i = 0; i < bytes.length; i += 0x8000)
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  return btoa(binary);
}

type Errors = {
  name?: string;
  description?: string;
  /** The SKILL.md text: path, frontmatter and size problems. */
  skillMd?: string;
  files?: string;
  /** By file path. */
  file: Record<string, string>;
};

export function SkillDialog({
  skill,
  onClose,
  onSaved,
}: {
  /** Absent for *New skill*. */
  skill?: Skill;
  onClose: () => void;
  onSaved: (saved: Skill) => void;
}) {
  const ids = useId();
  const folderInput = useRef<HTMLInputElement>(null);
  const zipInput = useRef<HTMLInputElement>(null);
  const original = skill?.files.find((f) => f.path === SKILL_MD)?.content ?? '';
  const parts = splitSkillMd(original);
  const [name, setName] = useState(skill?.name ?? '');
  const [description, setDescription] = useState(skill?.description ?? '');
  const [body, setBody] = useState(parts.body);
  const [extra, setExtra] = useState<string[]>(parts.extra);
  const [others, setOthers] = useState<SkillFile[]>(
    () => skill?.files.filter((f) => f.path !== SKILL_MD) ?? [],
  );
  const [note, setNote] = useState('');
  const [errors, setErrors] = useState<Errors>({ file: {} });
  const [failure, setFailure] = useState<string | null>(null);
  const [importNote, setImportNote] = useState<string | null>(null);

  const skillMd: SkillFile = {
    path: SKILL_MD,
    content: buildSkillMd(name.trim(), description, body, extra),
    executable: false,
  };
  const files: SkillFile[] = [skillMd, ...others];
  const nextVersion = skill ? skill.latest_version + 1 : 1;

  /** The server's pointers (`/name`, `/files/2/path`, ...) as the fields they belong to. */
  const showServerErrors = (error: unknown): void => {
    const fields = fieldErrors(error);
    const mapped: Errors = { file: {} };
    let unplaced = false;
    for (const [pointer, message] of Object.entries(fields)) {
      const [head, index, leaf] = pointer.split('/');
      if (head === 'name') mapped.name ??= message;
      else if (head === 'files' && index === undefined) mapped.files ??= message;
      else if (head === 'files' && leaf !== undefined) {
        const path = files[Number(index)]?.path;
        if (path === SKILL_MD) mapped.skillMd ??= message;
        else if (path !== undefined) mapped.file[path] ??= message;
        else unplaced = true;
      } else unplaced = true;
    }
    setErrors(mapped);
    if (Object.keys(fields).length === 0 || unplaced)
      setFailure(errorDetail(error, 'Could not save the skill.'));
  };

  const failed = (error: unknown): void => {
    if (problemReason(error) === 'skill_name_taken')
      setErrors({ name: 'A skill with this name already exists.', file: {} });
    else if (toApiError(error).kind === 'version_conflict') {
      refreshThreads();
      setFailure('This skill changed; close this dialog and open it again.');
    } else if (toApiError(error).status === 422) showServerErrors(error);
    else setFailure(errorDetail(error, 'Could not save the skill.'));
  };

  const save = useMutation<Skill, Error, undefined>({
    mutationFn: guardedMutationFn(() => {
      const change_note = note.trim() === '' ? undefined : note.trim();
      return skill
        ? updateSkill(skill.id, skill.version, { files, ...(change_note ? { change_note } : {}) })
        : createSkill(
            { name: name.trim(), files, ...(change_note ? { change_note } : {}) },
            newIdempotencyKey(),
          );
    }),
    retry: false,
    onSuccess: (saved) => {
      refreshThreads();
      notify({ title: `${saved.name} saved as v${String(saved.latest_version)}` });
      onSaved(saved);
    },
    onError: failed,
  });

  const zip = useMutation<Skill, Error, File>({
    mutationFn: guardedMutationFn(async (file: File) =>
      importSkill({
        ...(name.trim() ? { name: name.trim() } : {}),
        zip_base64: await toBase64(file),
      }),
    ),
    retry: false,
    onSuccess: (saved) => {
      refreshThreads();
      notify({ title: `${saved.name} imported as v${String(saved.latest_version)}` });
      onSaved(saved);
    },
    onError: failed,
  });

  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    setFailure(null);
    const found: Errors = { file: {} };
    if (!skill && !NAME.test(name.trim()))
      found.name = 'Name the skill in lower case with dashes, like release-notes.';
    if (description.trim() === '') found.description = 'Describe when the agent should use it.';
    setErrors(found);
    if (found.name !== undefined || found.description !== undefined) return;
    save.mutate(undefined);
  };

  const importFolder = async (list: FileList | null): Promise<void> => {
    if (!list || list.length === 0) return;
    setFailure(null);
    const read = await readFolder([...list]);
    if (typeof read === 'string') {
      setFailure(read);
      return;
    }
    const md = read.find((f) => f.path === SKILL_MD);
    if (!md) {
      setFailure('The folder needs a SKILL.md at its top.');
      return;
    }
    const front = readFrontmatter(md.content);
    const split = splitSkillMd(md.content);
    if (!skill && name.trim() === '' && front.name !== '') setName(front.name);
    if (front.description !== '') setDescription(front.description);
    setBody(split.body);
    setExtra(split.extra);
    setOthers(read.filter((f) => f.path !== SKILL_MD));
    setErrors({ file: {} });
    setImportNote(
      `Imported ${String(read.length)} file${read.length === 1 ? '' : 's'} from the folder.`,
    );
  };

  const importZip = (list: FileList | null): void => {
    const file = list?.[0];
    if (!file) return;
    setFailure(null);
    if (file.size > MAX_ZIP) {
      setFailure('The zip is over 512 KiB.');
      return;
    }
    zip.mutate(file);
  };

  const busy = save.isPending || zip.isPending;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent className="@min-[600px]:w-[min(900px,calc(100%-32px))]">
        <form onSubmit={submit} className="flex flex-col" noValidate>
          <DialogHeader>
            <DialogTitle>{skill ? `Edit ${skill.name}` : 'New skill'}</DialogTitle>
            <DialogDescription>
              Saving creates version v{nextVersion}. Threads started later use it; running threads
              keep theirs.
            </DialogDescription>
          </DialogHeader>
          <div className="grid grid-cols-1 gap-5 px-5 py-3 min-[720px]:grid-cols-[minmax(0,1fr)_330px]">
            <div className="flex min-w-0 flex-col gap-3.5">
              <div className="grid grid-cols-1 gap-3 min-[520px]:grid-cols-2">
                <Field label="Name" htmlFor={`${ids}-name`} error={errors.name}>
                  <Input
                    id={`${ids}-name`}
                    value={name}
                    readOnly={skill !== undefined}
                    autoComplete="off"
                    placeholder="release-notes"
                    className="font-mono"
                    aria-invalid={errors.name !== undefined}
                    onChange={(e) => {
                      setName(e.target.value);
                    }}
                  />
                </Field>
                <Field label="Description" htmlFor={`${ids}-desc`} error={errors.description}>
                  <Input
                    id={`${ids}-desc`}
                    value={description}
                    autoComplete="off"
                    placeholder="When should an agent use this skill?"
                    aria-invalid={errors.description !== undefined}
                    onChange={(e) => {
                      setDescription(e.target.value);
                    }}
                  />
                </Field>
              </div>
              <Field label="SKILL.md" htmlFor={`${ids}-body`} error={errors.skillMd}>
                <Textarea
                  id={`${ids}-body`}
                  rows={14}
                  value={body}
                  placeholder={'# Title\n\nInstructions the agent follows…'}
                  className="min-h-70 font-mono text-[12.5px]"
                  aria-invalid={errors.skillMd !== undefined}
                  onChange={(e) => {
                    setBody(e.target.value);
                  }}
                />
              </Field>
            </div>
            <div className="flex min-w-0 flex-col gap-3.5 min-[720px]:border-l min-[720px]:border-line min-[720px]:pl-5">
              <fieldset className="flex flex-col gap-1.5">
                <legend className="mb-1 text-sm font-medium">Files</legend>
                {files.map((f) => (
                  <div key={f.path}>
                    <div className="flex items-center gap-2 rounded-md border border-line bg-surface px-2.5 py-1.5 text-md">
                      <Icon icon={FileText} size={14} className="shrink-0 text-fg-3" />
                      <span className="min-w-0 flex-1 font-mono text-xs break-all">{f.path}</span>
                      <span className="text-sm text-fg-3">{kb(sizeOf(f))}</span>
                      {f.path === SKILL_MD ? null : (
                        <Button
                          type="button"
                          variant="ghost"
                          size="icon-sm"
                          aria-label={`Remove ${f.path}`}
                          onClick={() => {
                            setOthers((current) => current.filter((o) => o.path !== f.path));
                          }}
                        >
                          <Icon icon={X} size={12} />
                        </Button>
                      )}
                    </div>
                    {errors.file[f.path] ? (
                      <span className="text-sm text-bad-ink">{errors.file[f.path]}</span>
                    ) : null}
                  </div>
                ))}
                {errors.files ? <span className="text-sm text-bad-ink">{errors.files}</span> : null}
                <div className="flex flex-wrap gap-2">
                  <Button
                    type="button"
                    size="sm"
                    disabled={busy}
                    onClick={() => folderInput.current?.click()}
                  >
                    <Icon icon={Plus} size={14} />
                    Import folder
                  </Button>
                  {skill ? null : (
                    <Button
                      type="button"
                      size="sm"
                      disabled={busy}
                      onClick={() => zipInput.current?.click()}
                    >
                      <Icon icon={Plus} size={14} />
                      Import zip
                    </Button>
                  )}
                </div>
                <input
                  ref={folderInput}
                  type="file"
                  multiple
                  hidden
                  aria-label="Skill folder"
                  {...({ webkitdirectory: '' } as Record<string, string>)}
                  onChange={(e) => {
                    const list = e.target.files;
                    void importFolder(list).finally(() => {
                      e.target.value = '';
                    });
                  }}
                />
                <input
                  ref={zipInput}
                  type="file"
                  accept=".zip,application/zip"
                  hidden
                  aria-label="Skill zip"
                  onChange={(e) => {
                    importZip(e.target.files);
                    e.target.value = '';
                  }}
                />
                <span className="text-sm text-fg-3">
                  Scripts, templates and references next to SKILL.md. Importing a folder replaces
                  the file list.
                  {skill ? '' : ' A zip creates the skill at once.'}
                </span>
                {importNote ? (
                  <span role="status" className="text-sm text-fg-2">
                    {importNote}
                  </span>
                ) : null}
              </fieldset>
              <Field label="Change note" htmlFor={`${ids}-note`}>
                <Input
                  id={`${ids}-note`}
                  value={note}
                  autoComplete="off"
                  placeholder="What changed in this version?"
                  onChange={(e) => {
                    setNote(e.target.value);
                  }}
                />
              </Field>
            </div>
          </div>
          {failure ? (
            <p role="alert" className="px-5 pb-2 text-md text-bad-ink">
              {failure}
            </p>
          ) : null}
          <DialogFooter>
            <Button type="button" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={busy}>
              {skill ? 'Save new version' : 'Create skill'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
