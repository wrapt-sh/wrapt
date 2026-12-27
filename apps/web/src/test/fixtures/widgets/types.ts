/**
 * The widget fixture API's types (KR7's fixture `widgets` API). Hand-written until KR7 merges.
 *
 * TODO(orchestrator): when KR7 merges, replace these with the generated
 * `components['schemas']['Widget']`, `['WidgetPatch']` and the list response. They match the
 * generated schema field for field, so nothing else changes.
 */
export type WidgetStatus = 'todo' | 'doing' | 'done';

export interface Widget {
  id: string;
  /** `WG-<n>`. */
  key: string;
  title: string;
  status: WidgetStatus;
  labels: string[];
  note?: string | null;
  priority?: number | null;
  assignee?: string | null;
  due_on?: string | null;
  gadget?: string | null;
  archived_at?: string | null;
  created_at: string;
  updated_at: string;
  version: number;
}

/** Merge-patch body of `PATCH /api/v1/widgets/{key}`. */
export interface WidgetPatch {
  title?: string;
  status?: WidgetStatus;
  labels?: string[];
  note?: string | null;
  priority?: number | null;
  assignee?: string | null;
  due_on?: string | null;
  gadget?: string | null;
  expected_version?: number;
}

/** `GET /api/v1/widgets`. */
export interface WidgetList {
  items: Widget[];
  next_cursor: string | null;
}
