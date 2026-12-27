import { StatusGlyph } from '@wrapt/ui';
import { taskStatusLabel } from '../format';

type Glyph = Parameters<typeof StatusGlyph>[0]['status'];

const GLYPHS: Record<string, Glyph> = {
  suggested: 'suggested',
  backlog: 'backlog',
  todo: 'todo',
  in_progress: 'doing',
  in_review: 'review',
  done: 'done',
  canceled: 'canceled',
};

/** Tasks' status circle for a task's status (the same look the Tasks screens draw). */
export function TaskStatusGlyph({ status }: { status: string }) {
  return <StatusGlyph status={GLYPHS[status] ?? 'todo'} label={taskStatusLabel(status)} />;
}
