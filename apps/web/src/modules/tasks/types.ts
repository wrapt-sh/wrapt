/** Server-generated Tasks DTOs and the documented client helpers (plan D1, H1). */
import type { CreateTask as GeneratedCreateTask } from '@wrapt/api-client/platform';

/** Rust defaults `type` to `dev`; the generator makes defaulted properties required. */
export type CreateTask = Omit<GeneratedCreateTask, 'type'> &
  Partial<Pick<GeneratedCreateTask, 'type'>>;
// The generated alias is not yet re-exported by the platform package's public barrel.
export type TaskAttachment = NonNullable<
  import('@wrapt/api-client/platform').Task['attachments']
>[number];

export type {
  Json,
  Actor,
  TaskStatus,
  StatusCategory,
  Priority,
  CancelReason,
  TaskVisibility,
  Mode,
  OriginChannel,
  RelationKind,
  CompletedWindow,
  Attribution,
  Source,
  SourceInput,
  DuplicateHint,
  SuggestionInfo,
  ChildCounts,
  LabelRef,
  Label,
  TaskSummary,
  Task,
  TaskPatch,
  MoveTask,
  AcceptSuggestion,
  DismissSuggestion,
  SetVisibility,
  EditDescription,
  DescriptionConflict,
  NewRelation,
  Relation,
  CodeLink,
  LinkCode,
  FieldOptions,
  FieldDefDto,
  TaskType,
  BatchUpdateItem,
  BatchUpdate,
  BatchUpdateResult,
  Scalar,
  QueryValue,
  QueryOp,
  Condition,
  Filter,
  SortKey,
  GroupKey,
  GroupBy,
  QueryRequest,
  TaskQueryRequest,
  TasksQueryBody,
  FlatPage,
  TaskGroup,
  GroupedPage,
  TaskPage,
  TaskViewLayout,
  BuiltInView,
  SavedTaskView,
} from '@wrapt/api-client/platform';
