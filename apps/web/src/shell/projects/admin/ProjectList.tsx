import { Button, Pill } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useShellServices } from '@/shell/services';
import type { ProjectListEntry } from '../api';
import { ProjectDot } from '../ProjectChip';
import { projectModules } from './labels';
import { moduleIsHere } from '@/shell/plugins/missing';
import type { ModuleRegistry } from '@/shell/registry';
import { membersQuery, resourcesQuery } from './queries';
import { Panel, TH } from './ui';

/** The grid of the mockup's `.prj-shared` block. */
const shared = (registry: ModuleRegistry): readonly [string, string][] => [
  ['Users and groups', 'Admin → Users; people get access project by project'],
  ['Account pool and dev machines', 'Admin → Account pool, Threads'],
  ['Audit trail', 'Admin → Audit, filterable by project'],
  [
    'Integration apps',
    `${[
      'GitHub App',
      ...(moduleIsHere('meetings', registry) ? ['Google'] : []),
      ...(moduleIsHere('revenue', registry) ? ['Stripe'] : []),
    ].join(', ')}; each project picks its own resources`,
  ],
  ['Skills library', 'Admin → Skills; links stay with projects'],
  [
    'Your settings and connections',
    moduleIsHere('crm', registry) ? 'Personal keys, Gmail' : 'Personal keys',
  ],
];

const dash = <span className="text-fg-3">–</span>;

function ProjectRow({ entry, onOpen }: { entry: ProjectListEntry; onOpen: (id: string) => void }) {
  const { api, registry, user } = useShellServices();
  const moduleCount = projectModules(registry).length;
  const { project } = entry;
  const members = useQuery(membersQuery(api, project.slug));
  const repos = useQuery(resourcesQuery(api, project.slug, 'github_repo'));
  const memberCount = members.data?.items.length;
  const notMember =
    user.role === 'admin' &&
    members.data !== undefined &&
    !members.data.items.some((m) => m.user_id === user.id);
  const repoCount = repos.data?.items.length;
  const archived = project.status === 'archived';
  return (
    <tr className="border-b border-line align-middle last:border-b-0">
      <td className="px-2.5 py-2">
        <div className="flex items-center gap-2">
          <ProjectDot slug={project.slug} />
          <div>
            <div className="font-medium">
              {project.name}{' '}
              <span className="font-mono text-[11px] font-normal text-fg-3">/{project.slug}</span>
            </div>
            <div className="max-w-85 text-sm text-fg-3">{project.description}</div>
          </div>
        </div>
      </td>
      <td className="px-2.5 py-2">
        {String(moduleCount - entry.modules_off.length)} of {String(moduleCount)}
      </td>
      <td className="px-2.5 py-2">
        {memberCount === undefined ? dash : String(memberCount)}
        {notMember ? <span className="text-xs text-fg-3"> (you: workspace admin)</span> : null}
      </td>
      <td className="px-2.5 py-2">
        {repoCount === undefined || repoCount === 0 ? dash : String(repoCount)}
      </td>
      <td className="px-2.5 py-2">
        <Pill variant={archived ? 'idle' : 'run'}>{archived ? 'Archived' : 'Active'}</Pill>
      </td>
      <td className="px-2.5 py-2 text-right">
        <Button
          size="sm"
          aria-label={`Open ${project.name}`}
          onClick={() => {
            onOpen(project.id);
          }}
        >
          Open
        </Button>
      </td>
    </tr>
  );
}

/** The project list of Admin → Projects (`mockup` `prjList`, without the open-threads column). */
export function ProjectList({
  entries,
  onOpen,
}: {
  entries: readonly ProjectListEntry[];
  onOpen: (id: string) => void;
}) {
  const { registry } = useShellServices();
  return (
    <div className="flex flex-col gap-4">
      <Panel
        title="Projects"
        aside="Each project has its own modules and data; people see only the projects they are in"
      >
        <div className="overflow-x-auto px-3.5 pb-3.5">
          <table aria-label="Projects" className="w-full border-collapse text-md">
            <thead>
              <tr className="border-b border-line text-left text-[11.5px] text-fg-3">
                <th className={TH}>Project</th>
                <th className={TH}>Modules</th>
                <th className={TH}>Members</th>
                <th className={TH}>Repos</th>
                <th className={TH}>Status</th>
                <th className="px-2.5 py-1.5">
                  <span className="sr-only">Actions</span>
                </th>
              </tr>
            </thead>
            <tbody>
              {entries.map((entry) => (
                <ProjectRow key={entry.project.id} entry={entry} onOpen={onOpen} />
              ))}
            </tbody>
          </table>
        </div>
      </Panel>
      <Panel title="Shared by every project">
        <div className="grid grid-cols-1 gap-x-5 gap-y-3 px-3.5 pb-3.5 md:grid-cols-3">
          {shared(registry).map(([title, text]) => (
            <div key={title} className="flex flex-col gap-0.5">
              <b className="text-md font-medium">{title}</b>
              <span className="text-sm text-fg-3">{text}</span>
            </div>
          ))}
        </div>
      </Panel>
    </div>
  );
}
