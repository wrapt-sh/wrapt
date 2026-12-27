import { Button } from '@wrapt/ui';
import { setVisibility } from '../api';
import { useTaskCommand } from '../hooks/use-task-command';
import type { Task } from '../types';

export function TaskVisibility({ task, viewerId }: { task: Task; viewerId: string }) {
  const command = useTaskCommand();
  const restricted = task.visibility === 'restricted';
  return (
    <div className="space-y-1">
      <Button
        size="sm"
        variant="ghost"
        className="h-auto min-h-6 text-fg after:absolute after:inset-0 hover:bg-transparent max-md:h-auto"
        aria-label={`Set visibility: ${restricted ? 'Restricted' : 'Org'}`}
        disabled={command.disabled}
        title={command.reason ?? (restricted ? 'Share with the organization' : 'Restrict access')}
        onClick={() => {
          command.execute((key) =>
            setVisibility(
              task.key,
              {
                visibility: restricted ? 'org' : 'restricted',
                principals: restricted ? [] : [...new Set([...task.principals, viewerId])],
              },
              key,
            ),
          );
        }}
      >
        {restricted ? 'Restricted' : 'Org'}
      </Button>
      {command.detail && (
        <p role="alert" className="text-sm text-bad-ink">
          {command.detail}
        </p>
      )}
    </div>
  );
}
