import { StatusGlyph } from '@wrapt/ui';
import { statusLabel } from '../model/status';
import type { TaskStatus } from '../types';

export function TaskStatusIcon({ status }: { status: TaskStatus }) {
  return (
    <StatusGlyph
      status={status === 'in_progress' ? 'doing' : status === 'in_review' ? 'review' : status}
      label={statusLabel(status)}
    />
  );
}
