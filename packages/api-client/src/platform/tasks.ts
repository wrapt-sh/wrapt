/**
 * Tasks wire DTOs are aliases of the server's generated components (WK1b H1).
 * Shared here so mocks and the module use the same server contract without crossing app boundaries.
 */
import type { components } from '../generated/schema.ts';

// The generator represents unconstrained JSON values as unknown.
export type Json = components['schemas']['Task']['custom'][string];
export type Actor = components['schemas']['Actor'];
export type TaskStatus = components['schemas']['TaskStatus'];
export type StatusCategory = components['schemas']['StatusCategory'];
export type Priority = components['schemas']['Priority'];
export type CancelReason = components['schemas']['CancelReason'];
export type TaskVisibility = components['schemas']['TaskVisibility'];
export type Mode = components['schemas']['Mode'];
export type OriginChannel = components['schemas']['OriginChannel'];
export type RelationKind = components['schemas']['RelationKind'];
export type CompletedWindow = components['schemas']['CompletedWindow'];
export type Attribution = components['schemas']['Attribution'];
export type Source = components['schemas']['Source'];
export type SourceInput = components['schemas']['SourceInput'];
export type DuplicateHint = components['schemas']['DuplicateHint'];
export type SuggestionInfo = components['schemas']['SuggestionInfo'];
export type ChildCounts = components['schemas']['ChildCounts'];
export type LabelRef = components['schemas']['LabelRef'];
export type Label = components['schemas']['Label'];
export type TaskSummary = components['schemas']['TaskSummary'];
export type Task = components['schemas']['Task'];
export type TaskAttachment = components['schemas']['TaskAttachment'];
export type CreateTask = components['schemas']['CreateTask'];
export type UpdateTask = components['schemas']['UpdateTask'];
export type DescriptionConflict = components['schemas']['DescriptionConflict'];
export type TaskPatch = components['schemas']['TaskPatch'];
export type MoveTask = components['schemas']['MoveTask'];
export type AcceptSuggestion = components['schemas']['AcceptSuggestion'];
export type DismissSuggestion = components['schemas']['DismissSuggestion'];
export type SetVisibility = components['schemas']['SetVisibility'];
export type EditDescription = components['schemas']['EditDescription'];
export type NewRelation = components['schemas']['NewRelation'];
export type Relation = components['schemas']['Relation'];
export type CodeLink = components['schemas']['CodeLink'];
export type CodeLinkKind = components['schemas']['CodeLinkKind'];
export type CodeLinkState = components['schemas']['CodeLinkState'];
export type CodeLinkSource = components['schemas']['CodeLinkSource'];
export type CodeLinkRepository = components['schemas']['CodeLinkRepository'];
export type CodeLinkAuthor = components['schemas']['CodeLinkAuthor'];
export type CodeLinkUser = components['schemas']['CodeLinkUser'];
/** Body of `POST /tasks/{key}/code-links`. */
export type LinkCode = components['schemas']['LinkCode'];
export type FieldDefDto = components['schemas']['FieldDefDto'];
export type TaskType = components['schemas']['TaskType'];
export type BatchUpdateItem = components['schemas']['BatchUpdateItem'];
export type BatchUpdate = components['schemas']['BatchUpdate'];
export type BatchUpdateResult = components['schemas']['BatchUpdateResult'];
export type Scalar = components['schemas']['Scalar'];
export type QueryValue = components['schemas']['QueryValue'];
export type Condition = components['schemas']['Condition'];
export type Filter = components['schemas']['Filter'];
export type SortKey = components['schemas']['SortKey'];
export type GroupKey = components['schemas']['GroupKey'];
export type GroupBy = components['schemas']['GroupBy'];
export type QueryRequest = components['schemas']['QueryRequest'];
export type TaskViewLayout = components['schemas']['TaskViewLayout'];
export type BuiltInView = components['schemas']['BuiltInView'];
export type TasksQueryBody = components['schemas']['TasksQueryBody'];
export type QueryOp = components['schemas']['Op'];
export type TaskGroup = components['schemas']['Group_TaskSummary'];
export type GroupedPage = components['schemas']['GroupedPage_TaskSummary'];
export type TaskPage = components['schemas']['QueryResult_TaskSummary'];

/** Input helper: Rust defaults every query member; the generator makes defaulted members required. */
export type TaskQueryRequest = Partial<TasksQueryBody>;
/** Generic client page for full-task watchers and saved views, preserving generated page metadata. */
export type FlatPage<T = TaskSummary> = {
  [Key in keyof components['schemas']['Page_TaskSummary']]: Key extends 'items'
    ? T[]
    : components['schemas']['Page_TaskSummary'][Key];
};

/** Client interpretation of field-definition options, which are arbitrary JSON on the wire. */
export interface FieldOptions {
  choices?: string[];
  allow_other?: boolean;
  visible_if?: { field: string; in: Json[] } | null;
  integer?: boolean;
  min?: number | null;
  max?: number | null;
  max_len?: number | null;
  max_lines?: number | null;
  prefixes?: string[];
}

export interface SavedTaskView {
  id: string;
  query: QueryRequest;
  layout: TaskViewLayout;
}
