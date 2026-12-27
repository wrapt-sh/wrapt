import type { Skill, SkillSummary, SkillVersionSummary } from '@wrapt/api-client/platform';
import {
  Button,
  Drawer,
  DrawerBody,
  DrawerContent,
  DrawerHeader,
  DrawerTitle,
  Icon,
  Markdown,
  Pill,
} from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { FileText, Info, Lock, Pencil } from 'lucide-react';
import { useEffect, useState, type ReactNode } from 'react';
import { guardedMutationFn, notify, useShortcutScope } from '@/shell/sdk';
import { refreshThreads } from '../context/write';
import { Section } from '../context/Section';
import { errorDetail } from '../errors';
import { skillQuery, skillVersionsQuery } from './queries';
import { restoreSkillVersion } from './requests';
import { kb, SKILL_MD, sizeOf, skillBody, skillDay } from './skill-md';
import { ORIGIN_LABEL, SourceTag } from './SkillTags';

const ROW = 'flex items-center gap-2 rounded-md border border-line bg-surface px-2.5 py-2 text-md';

function Kv({ rows }: { rows: [label: string, value: ReactNode, mono?: boolean][] }) {
  return (
    <dl className="grid grid-cols-[84px_minmax(0,1fr)] items-center gap-x-2.5 gap-y-1.25 text-sm">
      {rows.map(([label, value, mono]) => (
        <div key={label} className="contents">
          <dt className="text-fg-3">{label}</dt>
          <dd className={mono ? 'min-w-0 truncate font-mono text-xs' : 'min-w-0 truncate'}>
            {value}
          </dd>
        </div>
      ))}
    </dl>
  );
}

function History({
  skill,
  versions,
  canWrite,
}: {
  skill: Skill;
  versions: readonly SkillVersionSummary[];
  canWrite: boolean;
}) {
  const restore = useMutation<Skill, Error, number>({
    mutationFn: guardedMutationFn((version: number) =>
      restoreSkillVersion(skill.id, version, skill.version),
    ),
    retry: false,
    onSuccess: (saved, version) => {
      refreshThreads();
      notify({
        title: `${saved.name} restored from v${String(version)} as v${String(saved.latest_version)}`,
      });
    },
    onError: (error) => {
      notify({
        title: 'Could not restore the version',
        description: errorDetail(error, 'Try again.'),
      });
    },
  });
  return (
    <Section title="Version history">
      <div className="flex flex-col gap-1.5">
        {versions.map((h) => (
          <div key={h.version} className={ROW}>
            <span className="font-mono">v{h.version}</span>
            <span className="min-w-0 flex-1">
              {/* The server keeps an empty note as sent; the mockup words it. */}
              {h.change_note || (h.version === 1 ? 'First version' : 'Updated')}
              <span className="text-sm text-fg-3">
                {' '}
                · {skillDay(h.created_at)} · {h.created_by}
              </span>
            </span>
            {h.version === skill.latest_version ? (
              <Pill variant="run">Current</Pill>
            ) : canWrite ? (
              <Button
                size="sm"
                aria-label={`Restore v${String(h.version)}`}
                disabled={restore.isPending}
                onClick={() => {
                  restore.mutate(h.version);
                }}
              >
                Restore
              </Button>
            ) : null}
          </div>
        ))}
      </div>
    </Section>
  );
}

/** The body of a library skill: description, version, the rendered SKILL.md, files and history. */
function LibraryBody({
  id,
  canWrite,
  onLoaded,
}: {
  id: string;
  canWrite: boolean;
  onLoaded: (skill: Skill) => void;
}) {
  const skill = useQuery(skillQuery(id));
  const history = useQuery(skillVersionsQuery(id));
  const data = skill.data;
  useEffect(() => {
    if (data) onLoaded(data);
  }, [data, onLoaded]);
  if (skill.isPending) return <p className="text-md text-fg-3">Loading the skill…</p>;
  if (skill.isError) return <p className="text-md text-fg-2">Could not load the skill.</p>;
  const k = skill.data;
  const md = k.files.find((f) => f.path === SKILL_MD)?.content ?? '';
  return (
    <>
      <Kv
        rows={[
          ['Version', `v${String(k.latest_version)}`, true],
          ['Updated', `${skillDay(k.updated_at)} · ${k.updated_by}`],
        ]}
      />
      <Section title="SKILL.md">
        <div
          data-slot="skill-md"
          className="rounded-lg border border-line bg-sunken px-4 py-3 text-[13px] leading-[1.55]"
        >
          <Markdown markdown={skillBody(md)} />
        </div>
      </Section>
      <Section title="Files">
        <div className="flex flex-col gap-1.5">
          {k.files.map((f) => (
            <div key={f.path} className={ROW}>
              <Icon icon={FileText} size={14} className="shrink-0 text-fg-3" />
              <span className="min-w-0 flex-1 truncate font-mono text-xs">{f.path}</span>
              <span className="text-sm text-fg-3">{kb(sizeOf(f))}</span>
            </div>
          ))}
        </div>
      </Section>
      {history.data ? <History skill={k} versions={history.data} canWrite={canWrite} /> : null}
    </>
  );
}

/**
 * The skill drawer (mockup `drawerSkill`): a library skill shows its rendered SKILL.md, files and
 * version history with Restore; a built-in shows what the API tells (it has no stored files).
 */
export function SkillDrawer({
  summary,
  canWrite,
  onClose,
  onEdit,
  onDelete,
}: {
  summary: SkillSummary;
  canWrite: boolean;
  onClose: () => void;
  onEdit: (skill: Skill) => void;
  onDelete: () => void;
}) {
  const [invoker] = useState(() =>
    document.activeElement instanceof HTMLElement ? document.activeElement : null,
  );
  const [loaded, setLoaded] = useState<Skill | null>(null);
  useShortcutScope('overlay:admin-skill', true);
  const library = summary.source === 'library' && summary.id != null;
  return (
    <Drawer
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DrawerContent finalFocus={() => invoker} aria-label={summary.name}>
        <DrawerHeader>
          <div className="flex items-center gap-2">
            <DrawerTitle className="font-mono text-md font-normal text-fg-2">
              {summary.name}
            </DrawerTitle>
            <SourceTag source={summary.source} />
            <span className="flex-1" />
            {library && canWrite ? (
              <>
                <Button
                  size="sm"
                  disabled={loaded === null}
                  onClick={() => {
                    if (loaded) onEdit(loaded);
                  }}
                >
                  <Icon icon={Pencil} size={14} />
                  Edit
                </Button>
                <Button size="sm" onClick={onDelete}>
                  Delete
                </Button>
              </>
            ) : null}
          </div>
        </DrawerHeader>
        <DrawerBody className="flex flex-col gap-5">
          <div>
            <h2 className="font-mono text-xl font-semibold">{summary.name}</h2>
            <p className="mt-1 text-md text-fg-3">{summary.description}</p>
          </div>
          {summary.source === 'built_in' ? (
            <>
              <div className="flex items-start gap-2 rounded-[7px] bg-sunken px-3 py-2.25 text-[12.5px]">
                <Icon icon={Lock} size={14} className="mt-px shrink-0 text-fg-3" />
                <span>
                  Built-in skills ship with the thread image and cannot be edited here. They change
                  with the next image.
                </span>
              </div>
              {summary.origin ? <Kv rows={[['Shipped by', ORIGIN_LABEL[summary.origin]]]} /> : null}
            </>
          ) : library && summary.id ? (
            <LibraryBody id={summary.id} canWrite={canWrite} onLoaded={setLoaded} />
          ) : (
            <div className="flex items-start gap-2 text-sm text-fg-2">
              <Icon icon={Info} size={14} className="mt-0.5 shrink-0" />
              <span>This skill has no stored content.</span>
            </div>
          )}
        </DrawerBody>
      </DrawerContent>
    </Drawer>
  );
}
