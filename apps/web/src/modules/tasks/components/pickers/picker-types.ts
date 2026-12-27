import type { PatchFields } from '@/shell/sdk';
import type { Task, TaskPatch } from '../../types';

/** What every property picker reports: the optimistic fields and, when it differs, the command body. */
export type ApplyProperty = (fields: PatchFields<Task>, body?: TaskPatch) => void;

/** The props every picker shares. */
export interface PickerBaseProps {
  /** Called with the changed fields; pickers never close themselves, their host does. */
  onApply: ApplyProperty;
  /** Focus the filter field on mount (a popup that just opened). */
  focusOnOpen?: boolean | undefined;
  /** ArrowLeft in an empty filter: leave the submenu. */
  onBack?: (() => void) | undefined;
  /** Escape; when given it is stopped, otherwise it bubbles to the enclosing popup. */
  onEscape?: (() => void) | undefined;
}

/** The sentinel option value for "none" choices (no assignee). */
export const NONE = '__none__';
