import { Button, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { GitBranch, X } from 'lucide-react';
import { EntityChip, PersonName, usePluginEnabled } from '@/shell/sdk';
import { optionsQuery, threadQuery } from '../api';
import { clockTime, sizeLabel } from '../format';
import { useInfoPanel } from '../hooks/use-info-panel';
import { pullRequestState, type PullRequestState } from '../pr-chip';
import type { Thread } from '../types';
import { AgentSection } from './AgentSection';
import { MembersSection } from './MembersSection';
import { RefsSection } from './RefsSection';
import { chipState, Faint, humanize, Kv, Section } from './Section';
import { UsageSection } from './UsageSection';

/** "14:05" today, else "Oct 24, 14:05". */
function startedText(iso: string): string {
  const d = new Date(iso);
  const now = new Date();
  if (d.toDateString() === now.toDateString()) return clockTime(iso);
  const day = d.toLocaleDateString('en', { month: 'short', day: 'numeric' });
  return `${day}, ${clockTime(iso)}`;
}

function TaskSection({ thread }: { thread: Thread }) {
  const tasksOn = usePluginEnabled('tasks');
  const task = thread.task ?? null;
  if (!tasksOn && !task) return null;
  return (
    <Section title="Task">
      {task ? (
        <>
          <div className="flex flex-wrap gap-1.5">
            <EntityChip
              refId={task.ref}
              title={task.title ?? undefined}
              state={chipState(task.state)}
            />
          </div>
          <div className="mt-1 text-sm text-fg-3">
            {task.chip_state ? `${humanize(task.chip_state)} · ` : ''}
            Started by <PersonName userId={thread.owner_id} />
          </div>
        </>
      ) : (
        <Faint>No linked task</Faint>
      )}
    </Section>
  );
}

function MachineSection({ thread }: { thread: Thread }) {
  const options = useQuery(optionsQuery());
  const machine = thread.machine ?? null;
  const vm = machine
    ? [machine.label, machine.zone].filter((p) => p != null && p !== '').join(' · ') || 'Starting'
    : 'Not started';
  return (
    <Section title="Machine">
      <Kv
        rows={[
          ['VM', vm, true],
          ['Image', machine?.image ?? '–', true],
          ['Size', sizeLabel(thread.size, options.data?.sizes)],
          ['Started', machine?.started_at ? startedText(machine.started_at) : '–'],
        ]}
      />
    </Section>
  );
}

function ProjectSection({ thread }: { thread: Thread }) {
  const { project, repos } = thread;
  return (
    <Section title="Project">
      {project || repos.length > 0 ? (
        <>
          {project ? <div className="mb-1 font-medium">{project.name}</div> : null}
          {repos.map((repo) => (
            <div key={repo.repo} className="flex items-center gap-2 py-1.25 text-md">
              <Icon icon={GitBranch} size={14} className="shrink-0 text-fg-3" />
              <span className="min-w-0 truncate">{repo.repo}</span>
              <span className="ml-auto max-w-[50%] truncate font-mono text-2xs text-fg-3">
                {repo.branch}
              </span>
            </div>
          ))}
        </>
      ) : (
        <Faint>No project</Faint>
      )}
    </Section>
  );
}

const PR_STATE: Record<PullRequestState, string> = {
  draft: 'Draft',
  open: 'Open',
  failed: 'Checks failed',
  pending: 'Checks running',
  ready: 'Ready to merge',
  merged: 'Merged',
  closed: 'Closed',
};

function PullRequestsSection({ thread }: { thread: Thread }) {
  return (
    <Section title="Pull requests">
      {thread.pull_requests.length === 0 ? <Faint>None yet</Faint> : null}
      {thread.pull_requests.map((pr) => (
        <div key={pr.id} className="flex items-center gap-2 py-1 text-md">
          <a
            href={pr.url}
            target="_blank"
            rel="noreferrer noopener"
            className="min-w-0 truncate text-accent-ink hover:underline"
          >
            {pr.repo}#{pr.number}
          </a>
          <span className="ml-auto text-sm text-fg-3">{PR_STATE[pullRequestState(pr)]}</span>
        </div>
      ))}
    </Section>
  );
}

const TAG = 'rounded-sm bg-sunken px-1.5 py-0.5 font-mono text-2xs';

/**
 * The thread's skills by name (ADR-0094, mockup `threadSkillsHTML`): the library skills with the
 * version the thread pinned (`release-notes v3`), then the built-in image skills. Without the
 * skill list (an older thread) the image's skill names are shown as before.
 */
function WraptSection({ thread }: { thread: Thread }) {
  const wrapt = thread.harness ?? null;
  const skills = thread.skills ?? null;
  if (!wrapt && (skills ?? []).length === 0) return null;
  const library = (skills ?? []).filter((s) => !s.builtin);
  const listed = (skills ?? []).filter((s) => s.builtin).map((s) => s.name);
  // Not listed on the thread (the project's choice) but still installed: dimmed.
  const installed = listed.length === 0 ? (wrapt?.skills ?? []) : listed;
  const dimmed = skills !== null && listed.length === 0 && installed.length > 0;
  return (
    <Section title="Wrapt">
      {skills !== null ? (
        library.length > 0 ? (
          <div className="flex flex-wrap gap-1.5" data-slot="library-skills">
            {library.map((s) => (
              <span key={s.name} className={TAG}>
                {s.name}
                {s.version != null ? ` v${String(s.version)}` : ''}
              </span>
            ))}
          </div>
        ) : (
          <div className="text-sm text-fg-3">No library skills</div>
        )
      ) : null}
      {installed.length > 0 ? (
        <>
          {skills !== null ? (
            <div className="mt-2 mb-1 text-[11.5px] text-fg-3">
              {dimmed
                ? 'Built-in skills are not listed (still installed)'
                : 'Built-in, listed on the thread'}
            </div>
          ) : null}
          <div className="flex flex-wrap gap-1.5" data-slot="builtin-skills">
            {installed.map((name) => (
              <span key={name} className={dimmed ? `${TAG} opacity-55` : TAG}>
                {name}
              </span>
            ))}
          </div>
        </>
      ) : null}
      {wrapt ? (
        <div className="mt-1.5 text-sm text-fg-3">
          {['Claude Code, Codex and OpenCode', ...wrapt.tools].join(' · ')}
        </div>
      ) : null}
    </Section>
  );
}

/**
 * The Info panel of `/threads/$key` (PRD-04 section 6, mockup `.ctx`): the thread's task, loop,
 * project, machine and wrapt, then references, people, pull requests and usage. Nothing about
 * accounts or company data: both are administration, not thread information (D12).
 */
export default function InfoPanel({ threadKey }: { threadKey: string }) {
  const query = useQuery(threadQuery(threadKey));
  const { close } = useInfoPanel();
  const thread = query.data;
  if (!thread) return null;
  return (
    <>
      <div className="flex items-center justify-between">
        <h3 className="text-[13px] font-semibold">Info</h3>
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label="Close info"
          title="Close"
          onClick={close}
        >
          <Icon icon={X} size={14} />
        </Button>
      </div>
      <TaskSection thread={thread} />
      {thread.loop_run ? (
        <Section title="Started by a loop">
          <div className="flex flex-wrap gap-1.5">
            <EntityChip
              refId={thread.loop_run.ref.split('/')[0] ?? thread.loop_run.ref}
              {...(thread.loop_run.title ? { title: thread.loop_run.title } : {})}
              state={chipState(thread.loop_run.state)}
            />
          </div>
        </Section>
      ) : null}
      <ProjectSection thread={thread} />
      <AgentSection thread={thread} />
      <MachineSection thread={thread} />
      <WraptSection thread={thread} />
      <RefsSection thread={thread} />
      <MembersSection thread={thread} />
      <PullRequestsSection thread={thread} />
      <UsageSection thread={thread} />
    </>
  );
}
