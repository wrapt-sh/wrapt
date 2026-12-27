import { AgentMark, Button, Icon, type Agent } from '@wrapt/ui';
import { Clock, Play } from 'lucide-react';
import { EntityChip, PersonAvatar, PersonName, usePluginEnabled, useWriteState } from '@/shell/sdk';
import { nextText, triggersText } from '../format';
import type { LoopActions } from '../permissions';
import type { LoopDefinition, LoopEntity } from '../types';
import { MoreMenuButton } from './MoreMenuButton';
import type { LoopMenuAction } from './MoreMenu';
import { LoopStatusPill } from './StatusPill';

function agentOf(
  loopClass: string | null | undefined,
  def: LoopDefinition | undefined,
): { agent: Agent; name: string } | undefined {
  const cls = loopClass ?? def?.class ?? undefined;
  if (cls === undefined || cls === 'workflow') return undefined;
  if (def?.agent === 'codex') return { agent: 'codex', name: 'Codex' };
  if (def?.agent === 'claude' || cls === 'sandbox') return { agent: 'claude', name: 'Claude Code' };
  return { agent: 'loop', name: 'Agent' };
}

/**
 * The detail header (mockup `.d-head`, D7): key, status pill, agent, owner, task chip; the name;
 * the trigger line with the next fire; the actions.
 */
export function LoopHeader({
  entity,
  actions,
  publishLabel,
  onRunNow,
  onTest,
  onPause,
  onResume,
  onPublish,
  onMenu,
}: {
  entity: LoopEntity;
  actions: LoopActions;
  publishLabel: string;
  onRunNow: () => void;
  onTest: () => void;
  onPause: () => void;
  onResume: () => void;
  onPublish: () => void;
  onMenu: (action: LoopMenuAction) => void;
}) {
  const write = useWriteState();
  // Tasks off (PL7): the loop's task is its key as text, not a link into Tasks.
  const tasksOn = usePluginEnabled('tasks');
  const def = (entity.detail.current ?? entity.detail.draft)?.definition;
  const scheduled = (def?.triggers ?? []).some((t) => t.kind === 'cron' && Boolean(t.cron));
  const agent = agentOf(entity.class, def);
  const button = (
    key: keyof LoopActions,
    label: string,
    onClick: () => void,
    icon?: React.ReactNode,
  ) => {
    const action = actions[key];
    if (!action.visible) return null;
    const title = action.reason ?? write.label ?? undefined;
    return (
      <Button
        variant={action.primary ? 'primary' : 'default'}
        disabled={action.disabled || write.disabled}
        {...(title === undefined ? {} : { title })}
        onClick={onClick}
      >
        {icon}
        {label}
      </Button>
    );
  };
  return (
    <div role="group" aria-label="Loop header" className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-x-3.5 gap-y-1.5 text-[12.5px] text-fg-2">
        <span className="font-mono text-[11.5px] font-medium text-fg-3">{entity.key}</span>
        <LoopStatusPill status={entity.status} />
        {agent && (
          <span className="inline-flex items-center gap-1.5">
            <AgentMark agent={agent.agent} label={agent.name} />
            {agent.name}
          </span>
        )}
        <span className="inline-flex items-center gap-1.5">
          <PersonAvatar userId={entity.owner_id} size="sm" />
          <PersonName userId={entity.owner_id} />
        </span>
        {entity.task_ref ? (
          tasksOn ? (
            <EntityChip refId={entity.task_ref} />
          ) : (
            <span>{entity.task_ref}</span>
          )
        ) : null}
      </div>
      <h2 className="text-[21px] leading-tight font-semibold tracking-[-0.015em]">{entity.name}</h2>
      <div className="flex min-w-0 flex-wrap items-center gap-2 rounded-[7px] border border-line px-2.5 py-1.75 text-[12.5px]">
        <Icon icon={scheduled ? Clock : Play} size={13} />
        <span className="min-w-0 flex-1">{triggersText(def?.triggers)}</span>
        <span className="text-xs text-fg-3">
          {nextText({
            status: entity.status,
            nextFire: entity.detail.next_fires[0],
            scheduled,
          })}
        </span>
      </div>
      <div className="flex flex-wrap items-center gap-2">
        {button('runNow', 'Run now', onRunNow, <Icon icon={Play} size={13} />)}
        {button('test', 'Test', onTest)}
        {button('pause', 'Pause', onPause)}
        {button('resume', 'Resume', onResume)}
        {button('publish', publishLabel, onPublish)}
        <MoreMenuButton
          onAction={onMenu}
          items={{
            edit: actions.edit.visible,
            versions: actions.versions.visible,
            duplicate: actions.duplicate.visible,
            archive: actions.archive.visible,
          }}
        />
      </div>
    </div>
  );
}
