import { typeColor } from '../model/type-color';
import type { TaskType } from '../types';

/** The type as plain text with its colour dot (the drawer's header and the task rail). */
export function TaskTypeName({ type, label }: { type: TaskType | undefined; label: string }) {
  return (
    <span className="inline-flex min-w-0 items-center gap-1.75">
      <span
        aria-hidden="true"
        className="size-1.75 shrink-0 rounded-full"
        style={{ backgroundColor: typeColor(type ?? { key: label, color: '' }) }}
      />
      <span className="truncate">{type?.label ?? label}</span>
    </span>
  );
}

export function TaskTypeChip({ type, label }: { type: TaskType | undefined; label: string }) {
  return (
    <span className="inline-flex h-5 items-center gap-1.25 rounded-full px-2 pl-1.5 text-xs font-medium whitespace-nowrap text-fg-2 inset-ring inset-ring-line-2">
      <span
        aria-hidden="true"
        className="size-1.75 shrink-0 rounded-full"
        style={{ backgroundColor: typeColor(type ?? { key: label, color: '' }) }}
      />
      {type?.label ?? label}
    </span>
  );
}
