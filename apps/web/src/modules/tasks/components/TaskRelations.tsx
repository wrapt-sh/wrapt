import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState, type ReactNode } from 'react';
import { EntityRow, useEntity } from '@/shell/sdk';
import { addRelation, relationsQuery, removeRelation } from '../api';
import { useTaskCommand } from '../hooks/use-task-command';
import type { Relation, RelationKind, TaskSummary } from '../types';
import { RemoveLink } from './RemoveLink';
import { TaskLoading } from './TaskLoading';
import { TaskPickerDialog } from './TaskPickerDialog';
import { TaskSelect } from './TaskSelect';
import { TaskStatusIcon } from './TaskStatus';

const relationOptions = [
  { value: 'blocks', label: 'Blocks' },
  { value: 'blocked_by', label: 'Blocked by' },
  { value: 'relates_to', label: 'Related' },
  { value: 'duplicate_of', label: 'Duplicate of' },
] as const;

/** The task's relations as rows of the rail's Links; nothing without one. */
export function TaskRelations({ taskKey }: { taskKey: string }) {
  const query = useQuery(relationsQuery(taskKey));
  const command = useTaskCommand();
  return (
    <>
      {query.isPending && <TaskLoading label="Loading relations" />}
      {query.error && (
        <p role="alert" className="text-sm text-bad-ink">
          {query.error.message}
          <Button
            size="sm"
            onClick={() => {
              void query.refetch();
            }}
          >
            Retry relations
          </Button>
        </p>
      )}
      {query.data && (
        <TaskRelationsView
          taskKey={taskKey}
          relations={query.data}
          disabled={command.disabled}
          onRemove={(relation) => {
            command.execute((key) => removeRelation(relation.from, relation.id, key, relation.to));
          }}
        />
      )}
      {command.detail && (
        <p role="alert" className="text-sm text-bad-ink">
          {command.detail}
        </p>
      )}
    </>
  );
}

/** The other task of a relation: what the relation is, then the task's title. */
function RelatedTask({ refId, label }: { refId: string; label: string }) {
  const entity = useEntity(refId);
  const task = entity.data as TaskSummary | undefined;
  return (
    <EntityRow
      refId={refId}
      meta={`${label} · ${refId}`}
      title={task?.title ?? (entity.isError ? 'Not available' : refId)}
      {...(task ? { icon: <TaskStatusIcon status={task.status} /> } : {})}
    />
  );
}

export type RenderRelatedTask = (ref: string, label: string) => ReactNode;
const renderRelatedTask: RenderRelatedTask = (ref, label) => (
  <RelatedTask refId={ref} label={label} />
);

export function TaskRelationsView({
  taskKey,
  relations,
  onRemove,
  disabled,
  renderTask = renderRelatedTask,
}: {
  taskKey: string;
  relations: readonly Relation[];
  onRemove: (relation: Relation, other: string) => void;
  disabled: boolean;
  renderTask?: RenderRelatedTask;
}) {
  return relationOptions.map((group) => {
    const rows = relations.filter(
      (relation) =>
        (relation.kind === 'blocks'
          ? relation.from === taskKey
            ? 'blocks'
            : 'blocked_by'
          : relation.kind) === group.value,
    );
    if (!rows.length) return null;
    return (
      <div key={group.value} role="group" aria-label={group.label}>
        <ul className="flex flex-col gap-px">
          {rows.map((relation) => {
            const other = relation.from === taskKey ? relation.to : relation.from;
            const duplicate = relation.kind === 'duplicate_of' && relation.from !== taskKey;
            return (
              <li key={relation.id} className="group relative">
                {renderTask(other, duplicate ? 'Duplicate of this task' : group.label)}
                <RemoveLink
                  label={`Remove relation with ${other}`}
                  disabled={disabled}
                  onClick={() => {
                    onRemove(relation, other);
                  }}
                />
              </li>
            );
          })}
        </ul>
      </div>
    );
  });
}

export function AddRelationDialog({ taskKey, onClose }: { taskKey: string; onClose: () => void }) {
  const [kind, setKind] = useState('blocks');
  const [target, setTarget] = useState<TaskSummary>();
  const command = useTaskCommand();
  return (
    <TaskPickerDialog
      title="Add relation"
      exclude={taskKey}
      selected={target}
      onSelect={setTarget}
      onClose={onClose}
      disabled={command.disabled}
    >
      <TaskSelect label="Relation kind" value={kind} options={relationOptions} onChange={setKind} />
      <Button
        variant="primary"
        disabled={!target || command.disabled}
        onClick={() => {
          if (target)
            command.execute(
              (key) =>
                kind === 'blocked_by'
                  ? addRelation(target.key, { kind: 'blocks', target: taskKey }, key)
                  : addRelation(taskKey, { kind: kind as RelationKind, target: target.key }, key),
              onClose,
            );
        }}
      >
        Add relation
      </Button>
      {command.detail && (
        <p role="alert" className="text-sm text-bad-ink">
          {command.detail}
        </p>
      )}
    </TaskPickerDialog>
  );
}
