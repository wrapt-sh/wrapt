import type { Skill, SkillSummary } from '@wrapt/api-client/platform';
import { Button, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { lazy, Suspense, useState } from 'react';
import { useCurrentUser, ViewBarSlot } from '@/shell/sdk';
import { AdminPanel, TH } from './Frame';
import { skillsQuery } from './queries';
import { SourceTag } from './SkillTags';
import { skillDay } from './skill-md';

const Drawer = lazy(() => import('./SkillDrawer').then((m) => ({ default: m.SkillDrawer })));
const Editor = lazy(() => import('./SkillDialog').then((m) => ({ default: m.SkillDialog })));
const Delete = lazy(() =>
  import('./SkillDeleteDialog').then((m) => ({ default: m.SkillDeleteDialog })),
);

/** Library skills first, then the built-ins, each by name (mockup `skillsBody`). */
export function orderSkills(rows: readonly SkillSummary[]): SkillSummary[] {
  return [...rows].sort((a, b) =>
    a.source === b.source ? a.name.localeCompare(b.name) : a.source === 'library' ? -1 : 1,
  );
}

/**
 * Admin > Skills (ADR-0094, mockup `skillsBody`): the built-in and library skills. A row opens the
 * drawer; New skill, Edit, Delete and Restore are for administrators only.
 */
export function SkillsSection() {
  const viewer = useCurrentUser();
  const canWrite = viewer.role === 'admin';
  const skills = useQuery(skillsQuery());
  const rows = orderSkills(skills.data ?? []);
  const [openName, setOpenName] = useState<string | null>(null);
  const [editing, setEditing] = useState<{ skill: Skill } | { skill?: undefined } | null>(null);
  const [deleting, setDeleting] = useState<SkillSummary | null>(null);
  const opened = openName === null ? undefined : rows.find((r) => r.name === openName);

  return (
    <>
      {canWrite ? (
        <ViewBarSlot placement="end">
          <Button
            size="sm"
            variant="primary"
            onClick={() => {
              setEditing({});
            }}
          >
            <Icon icon={Plus} />
            New skill
          </Button>
        </ViewBarSlot>
      ) : null}
      <AdminPanel
        title="Skills"
        aside={
          <span className="text-sm text-fg-3">
            Instructions agents load on a thread. Built-in skills ship with the image and are
            read-only.
          </span>
        }
      >
        {skills.isPending ? <p className="px-3.5 py-3 text-md text-fg-3">Loading skills…</p> : null}
        {skills.isError ? (
          <p className="px-3.5 py-3 text-md text-fg-2">Could not load the skills.</p>
        ) : null}
        {rows.length > 0 ? (
          <div className="overflow-x-auto px-3.5 pb-3.5">
            <table className="w-full border-collapse text-md">
              <thead>
                <tr className="border-b border-line text-left text-[11.5px] text-fg-3">
                  <th className={TH}>Name</th>
                  <th className={TH}>Description</th>
                  <th className={TH}>Source</th>
                  <th className={TH}>Version</th>
                  <th className={TH}>Updated</th>
                </tr>
              </thead>
              <tbody>
                {rows.map((k) => (
                  <tr
                    key={k.name}
                    tabIndex={0}
                    aria-label={`Open ${k.name}`}
                    className="cursor-pointer border-b border-line align-middle last:border-b-0 hover:bg-hover focus-visible:bg-hover focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-accent"
                    onClick={() => {
                      setOpenName(k.name);
                    }}
                    onKeyDown={(event) => {
                      if (
                        event.target === event.currentTarget &&
                        (event.key === 'Enter' || event.key === ' ')
                      ) {
                        event.preventDefault();
                        setOpenName(k.name);
                      }
                    }}
                  >
                    <td className="px-2.5 py-2 font-mono font-medium">{k.name}</td>
                    <td className="max-w-105 px-2.5 py-2 text-fg-3">{k.description}</td>
                    <td className="px-2.5 py-2">
                      <SourceTag source={k.source} />
                    </td>
                    <td className="px-2.5 py-2 font-mono">
                      {k.latest_version != null ? `v${String(k.latest_version)}` : '–'}
                    </td>
                    <td className="px-2.5 py-2">
                      {k.updated_at ? skillDay(k.updated_at) : <span className="text-fg-3">–</span>}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        ) : null}
      </AdminPanel>
      {opened ? (
        <Suspense fallback={null}>
          <Drawer
            key={opened.name}
            summary={opened}
            canWrite={canWrite}
            onClose={() => {
              setOpenName(null);
            }}
            onEdit={(skill) => {
              setEditing({ skill });
            }}
            onDelete={() => {
              setDeleting(opened);
            }}
          />
        </Suspense>
      ) : null}
      {editing ? (
        <Suspense fallback={null}>
          <Editor
            key={editing.skill?.id ?? 'new'}
            {...(editing.skill ? { skill: editing.skill } : {})}
            onClose={() => {
              setEditing(null);
            }}
            onSaved={(saved) => {
              setEditing(null);
              setOpenName(saved.name);
            }}
          />
        </Suspense>
      ) : null}
      {deleting ? (
        <Suspense fallback={null}>
          <Delete
            skill={deleting}
            onClose={() => {
              setDeleting(null);
            }}
            onDeleted={() => {
              setDeleting(null);
              setOpenName(null);
            }}
          />
        </Suspense>
      ) : null}
    </>
  );
}
