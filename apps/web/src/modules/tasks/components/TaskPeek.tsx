import { useQuery } from '@tanstack/react-query';
import { useEntity, type PeekComponentProps, type RefComponentProps } from '@/shell/sdk';
import { typesQuery } from '../api';
import type { TaskSummary } from '../types';
import { TaskPanel } from './TaskPanel';
import { TaskTypeName } from './TaskTypeChip';

export default function TaskPeek({ refId, titleProps }: PeekComponentProps) {
  return <TaskPanel key={refId} taskKey={refId} compact {...(titleProps ? { titleProps } : {})} />;
}

export function TaskPeekHeader({ refId }: RefComponentProps) {
  const entity = useEntity(refId);
  const types = useQuery(typesQuery());
  const task = entity.data as TaskSummary | undefined;
  if (!task || entity.isError) return null;
  return (
    <TaskTypeName type={types.data?.find((type) => type.key === task.type)} label={task.type} />
  );
}
