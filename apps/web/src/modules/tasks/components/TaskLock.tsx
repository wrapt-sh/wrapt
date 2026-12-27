import { Icon } from '@wrapt/ui';
import { Lock } from 'lucide-react';
import type { TaskVisibility } from '../types';

export function TaskLock({ visibility }: { visibility: TaskVisibility }) {
  return visibility === 'restricted' ? (
    <Icon icon={Lock} size={12} label="Restricted" className="shrink-0 text-fg-3" />
  ) : null;
}
