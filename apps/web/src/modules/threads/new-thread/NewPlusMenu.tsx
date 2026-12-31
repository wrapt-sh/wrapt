import { Checkbox, Icon, Popover, PopoverContent, PopoverTrigger } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import {
  Check,
  ChevronRight,
  ClipboardList,
  ListChecks,
  Paperclip,
  Plug,
  Plus,
  Repeat,
  Zap,
  type LucideIcon,
} from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { useCurrentProject, usePluginEnabled } from '@/shell/sdk';
import { skillsQuery } from '../admin/queries';
import { RefSearch } from '../context/RefSearch';
import { draftPlan, draftPlanBlock, draftSkills, type DraftProps } from './draft';
import { PluginsPanel } from './PluginsPanel';
import {
  Faint,
  ICON_BUTTON,
  OPT,
  POP,
  PopBack,
  PopFoot,
  PopHead,
  PopTag,
  PopTags,
  WIDTH,
  WithError,
} from './popover-parts';

type Panel = 'menu' | 'task' | 'skills' | 'plugins';

function MenuItem({
  icon,
  label,
  extra,
  disabled,
  title,
  onClick,
}: {
  icon: LucideIcon;
  label: string;
  extra?: ReactNode;
  /** An unavailable item stays listed and says why in `title` and `extra` (THR-FR-30). */
  disabled?: boolean;
  title?: string | undefined;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      role="menuitem"
      className={`${OPT} disabled:cursor-default disabled:opacity-55`}
      disabled={disabled}
      title={title}
      onClick={onClick}
    >
      <Icon icon={icon} size={14} className="text-fg-2" />
      <span className="min-w-0 flex-1">{label}</span>
      {extra}
    </button>
  );
}

const CHEVRON = <Icon icon={ChevronRight} size={13} className="text-fg-3" />;

/** The skills ticked, in the project's order first so ticking one back restores its place. */
function toggled(
  current: readonly string[],
  project: readonly string[],
  name: string,
  on: boolean,
) {
  const set = new Set(on ? [...current, name] : current.filter((n) => n !== name));
  return [...project.filter((n) => set.has(n)), ...[...set].filter((n) => !project.includes(n))];
}

/**
 * `+` of the new-thread composer (mockup `plusPop`): *Link a task* (only with Tasks on),
 * *Skills*, *Plan first* (TC5: a check while on; disabled with its reason for a model without plan
 * mode), *Make it a loop…* (only with Loops on) and *Plugins*, under *Attach files* (TC6) and a
 * separator. Each but *Plan first* opens its panel in the same popover, with a back header.
 * With `attachOnly` (the created thread holds the message) only *Attach files* is offered.
 */
export function NewPlusMenu({
  draft,
  change,
  options,
  project,
  error,
  onAttach,
  attachOnly = false,
}: DraftProps & {
  /** *Attach files*: the composer opens its file picker. */
  onAttach: () => void;
  /** Only *Attach files*: the thread exists, so its task, skills and plugins cannot change. */
  attachOnly?: boolean;
}): ReactNode {
  const [open, setOpen] = useState(false);
  const [panel, setPanel] = useState<Panel>('menu');
  const tasksOn = usePluginEnabled('tasks');
  const loopsOn = usePluginEnabled('loops');
  const navigate = useNavigate();
  const current = useCurrentProject();
  const builtins = (useQuery(skillsQuery()).data ?? [])
    .filter((k) => k.source === 'built_in')
    .map((k) => k.name);
  const picked = draftSkills(draft, project);
  const planBlock = draftPlanBlock(draft, options, project);
  const planOn = draftPlan(draft, options, project);
  const back = (): void => {
    setPanel('menu');
  };
  const wide = panel !== 'menu';
  return (
    <WithError error={error}>
      <Popover
        open={open}
        onOpenChange={(next) => {
          setOpen(next);
          if (next) setPanel('menu');
        }}
      >
        <PopoverTrigger
          className={ICON_BUTTON}
          aria-label="Add"
          aria-haspopup="menu"
          title={
            attachOnly
              ? 'Attach files'
              : `Attach files, ${tasksOn ? 'link a task, ' : ''}skills, plan first, plugins`
          }
        >
          <Icon icon={Plus} size={18} />
        </PopoverTrigger>
        <PopoverContent
          side="top"
          align="start"
          aria-label="Add"
          className={`${wide ? WIDTH.wide : WIDTH.menu} ${POP}`}
        >
          {panel === 'menu' ? (
            <div role="menu" aria-label="Add" className="flex flex-col gap-px">
              <MenuItem
                icon={Paperclip}
                label="Attach files"
                onClick={() => {
                  setOpen(false);
                  onAttach();
                }}
              />
              {attachOnly ? null : (
                <>
                  <div role="separator" className="-mx-1.25 my-1 h-px flex-none bg-line" />
                  {tasksOn ? (
                    <MenuItem
                      icon={ListChecks}
                      label="Link a task"
                      extra={
                        draft.task ? (
                          <span className="font-mono text-sm text-fg-3">{draft.task.ref}</span>
                        ) : (
                          CHEVRON
                        )
                      }
                      onClick={() => {
                        setPanel('task');
                      }}
                    />
                  ) : null}
                  <MenuItem
                    icon={Zap}
                    label="Skills"
                    extra={
                      <>
                        <Faint>{picked.length + builtins.length}</Faint>
                        {CHEVRON}
                      </>
                    }
                    onClick={() => {
                      setPanel('skills');
                    }}
                  />
                  <MenuItem
                    icon={ClipboardList}
                    label="Plan first"
                    disabled={planBlock !== undefined}
                    title={planBlock}
                    extra={
                      planBlock !== undefined ? (
                        <Faint>{planBlock}</Faint>
                      ) : planOn ? (
                        <Icon icon={Check} size={14} />
                      ) : undefined
                    }
                    onClick={() => {
                      change({ plan: !planOn });
                      setOpen(false);
                    }}
                  />
                  {loopsOn ? (
                    <MenuItem
                      icon={Repeat}
                      label="Make it a loop…"
                      onClick={() => {
                        setOpen(false);
                        void navigate({
                          to: '/loops',
                          search: { new: 1, prompt: draft.text },
                        } as never);
                      }}
                    />
                  ) : null}
                  <MenuItem
                    icon={Plug}
                    label="Plugins"
                    extra={CHEVRON}
                    onClick={() => {
                      setPanel('plugins');
                    }}
                  />
                </>
              )}
            </div>
          ) : null}
          {panel === 'task' ? (
            <div role="group" aria-label="Link a task" className="flex flex-col gap-1">
              <PopBack label="Link a task" onBack={back} />
              <div className="px-1.5">
                <RefSearch
                  label="Task"
                  placeholder="Search tasks"
                  accept={(hit) => /^T-\d+$/.test(hit.ref)}
                  onPick={(hit) => {
                    change({ task: { ref: hit.ref, title: hit.title } });
                    setOpen(false);
                  }}
                  onClose={back}
                />
              </div>
              <PopFoot>
                The agent reads the task and what it links to: the call, notes, company and test.
              </PopFoot>
            </div>
          ) : null}
          {panel === 'skills' ? (
            <div role="group" aria-label="Skills" className="flex flex-col gap-px">
              <PopBack label="Skills" onBack={back} />
              <PopHead>
                From {current?.name ?? project?.name ?? 'the project'}; for this thread only
              </PopHead>
              {(options.skills ?? []).map((k) => (
                <div key={k.name} className={`${OPT} cursor-default`}>
                  <Checkbox
                    aria-label={k.name}
                    checked={picked.includes(k.name)}
                    onCheckedChange={(on) => {
                      change({ skills: toggled(picked, project?.skills ?? [], k.name, on) });
                    }}
                  />
                  <span aria-hidden="true" className="min-w-0 flex-1 truncate font-mono">
                    {k.name}
                  </span>
                  <span aria-hidden="true" className="text-sm text-fg-3">
                    v{k.latest_version}
                  </span>
                </div>
              ))}
              <PopHead>Built-in, always on</PopHead>
              <PopTags>
                {builtins.map((n) => (
                  <PopTag key={n} className="font-mono">
                    {n}
                  </PopTag>
                ))}
              </PopTags>
            </div>
          ) : null}
          {panel === 'plugins' ? (
            <div role="group" aria-label="Plugins" className="flex flex-col gap-px">
              <PluginsPanel onBack={back} />
            </div>
          ) : null}
        </PopoverContent>
      </Popover>
    </WithError>
  );
}
