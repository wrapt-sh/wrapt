import {
  Button,
  formatCalendarDate,
  Icon,
  Popover,
  PopoverContent,
  PopoverTrigger,
  PriorityGlyph,
  StatusGlyph,
  type Status,
} from '@wrapt/ui';
import { CircleUser, Ellipsis, Paperclip, Shapes, Tag, X } from 'lucide-react';
import { useId, useState, type ReactNode } from 'react';
import { usePeopleLookup } from '@/shell/sdk';
import { peopleOptions, type Person } from '../model/people';
import { priorityLabel } from '../model/priority';
import { STATUSES, statusLabel } from '../model/status';
import type { LabelRef, Priority, TaskStatus, TaskType } from '../types';
import {
  AssigneeList,
  DuePicker,
  PickerList,
  PriorityPicker,
  TagsPicker,
  TypePicker,
  type ApplyProperty,
} from './pickers';
import { TaskStatusIcon } from './TaskStatus';

// The pills open TG1's shared pickers (components/pickers) in popovers; there is no second picker set.

const PILL =
  'h-control-sm max-w-48 gap-1.5 rounded-full px-2.5 text-sm font-normal aria-invalid:border-bad';

const GLYPH_STATUS: Record<TaskStatus, Status> = {
  suggested: 'suggested',
  backlog: 'backlog',
  todo: 'todo',
  in_progress: 'doing',
  in_review: 'review',
  done: 'done',
  canceled: 'canceled',
};

/** Status choices for a new task: suggestions and cancellations only when the prefill carries them. */
export function creatableStatuses(current: TaskStatus): TaskStatus[] {
  return STATUSES.filter(
    (status) => (status !== 'suggested' && status !== 'canceled') || status === current,
  );
}

function PillError({ id, error }: { id?: string | undefined; error?: string | undefined }) {
  return error ? (
    <p id={id} role="alert" className="max-w-48 text-xs text-bad-ink">
      {error}
    </p>
  ) : null;
}

interface PillPickerProps {
  focusOnOpen: true;
  onEscape: () => void;
  close: () => void;
}

/** A pill that opens a shared picker in a popover; `children` renders the picker. */
function PickerPill({
  name,
  triggerLabel,
  icon,
  text,
  empty = false,
  error,
  disabled,
  keepOpen = false,
  children,
}: {
  name: string;
  triggerLabel: string;
  icon: ReactNode;
  /** The visible text; omitted for an icon-only pill. */
  text?: string | undefined;
  empty?: boolean;
  error?: string | undefined;
  disabled?: boolean | undefined;
  /** Multi-select pickers (Tags) stay open after each pick. */
  keepOpen?: boolean;
  children: (picker: PillPickerProps) => ReactNode;
}) {
  const errorId = useId();
  const [open, setOpen] = useState(false);
  const close = () => {
    setOpen(false);
  };
  return (
    <div className="flex min-w-0 flex-col items-start gap-1">
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger
          render={<Button size="sm" className={PILL} />}
          disabled={disabled === true}
          aria-label={triggerLabel}
          aria-invalid={error !== undefined}
          aria-describedby={error === undefined ? undefined : errorId}
        >
          {icon}
          {text === undefined ? null : (
            <span className={empty ? 'truncate text-fg-2' : 'truncate'}>{text}</span>
          )}
        </PopoverTrigger>
        <PopoverContent aria-label={name} className="w-56 gap-0 p-0" initialFocus={true}>
          {children({
            focusOnOpen: true,
            onEscape: close,
            close: keepOpen ? () => undefined : close,
          })}
        </PopoverContent>
      </Popover>
      <PillError id={errorId} error={error} />
    </div>
  );
}

export interface NewTaskPillsProps {
  status: TaskStatus;
  onStatus: (status: TaskStatus) => void;
  priority: Priority;
  onPriority: (priority: Priority) => void;
  assignee: string | null;
  onAssignee: (id: string | null) => void;
  viewer: Person;
  /** People seen on the loaded tasks, offered next to the viewer. */
  seen: readonly (string | null | undefined)[];
  typeKey: string;
  types: readonly TaskType[];
  onType: (key: string) => void;
  catalog: readonly LabelRef[];
  tags: readonly string[];
  onTags: (names: string[]) => void;
  due: string | null;
  onDue: (due: string | null) => void;
  /** The viewer's IANA time zone for the due-date shortcuts; the browser's when omitted. */
  zone?: string | undefined;
  /** 422 messages by pointer (`/priority`, `/type`, ...). */
  errors: Readonly<Record<string, string | undefined>>;
}

/** The row of property pills of the compact New task window. */
export function NewTaskPills(props: NewTaskPillsProps) {
  const { errors, viewer } = props;
  const ids = [...props.seen, props.assignee];
  const { people } = usePeopleLookup(ids);
  const assignees = peopleOptions(viewer, ids, people);
  const assigneeLabel = assignees.find((person) => person.id === props.assignee)?.label;
  const typeLabel = props.types.find((type) => type.key === props.typeKey)?.label ?? props.typeKey;
  const zone = props.zone ?? Intl.DateTimeFormat().resolvedOptions().timeZone;
  const labels: LabelRef[] = props.tags.map(
    (name) =>
      props.catalog.find((l) => l.name === name) ?? {
        id: `pending:${name}`,
        name,
        color: 'var(--s1)',
      },
  );
  const apply =
    (done: () => void): ApplyProperty =>
    (fields, body) => {
      if ('priority' in fields && fields.priority !== null) props.onPriority(fields.priority);
      if ('assignee_id' in fields) props.onAssignee(fields.assignee_id ?? null);
      if ('type' in fields && fields.type !== null) props.onType(fields.type);
      if ('due_date' in fields) props.onDue(fields.due_date ?? null);
      if ('labels' in fields)
        props.onTags(body?.labels ?? (fields.labels ?? []).map((l) => l.name));
      done();
    };
  return (
    <div role="group" aria-label="Task properties" className="flex flex-wrap items-start gap-1.5">
      <PickerPill
        name="Status"
        triggerLabel={`Status: ${statusLabel(props.status)}`}
        icon={
          <StatusGlyph
            status={GLYPH_STATUS[props.status]}
            label={statusLabel(props.status)}
            aria-hidden
          />
        }
        text={statusLabel(props.status)}
        error={errors['/status']}
      >
        {({ focusOnOpen, onEscape, close }) => (
          <PickerList
            label="Change status to…"
            options={creatableStatuses(props.status).map((status) => ({
              value: status,
              label: statusLabel(status),
              icon: <TaskStatusIcon status={status} />,
            }))}
            selected={[props.status]}
            focusOnOpen={focusOnOpen}
            onEscape={onEscape}
            onPick={(value) => {
              props.onStatus(value as TaskStatus);
              close();
            }}
          />
        )}
      </PickerPill>
      <PickerPill
        name="Priority"
        triggerLabel={`Priority: ${priorityLabel(props.priority)}`}
        icon={
          <PriorityGlyph
            priority={props.priority}
            label={priorityLabel(props.priority)}
            aria-hidden
          />
        }
        text={props.priority === 'none' ? 'Priority' : priorityLabel(props.priority)}
        empty={props.priority === 'none'}
        error={errors['/priority']}
      >
        {({ close, ...picker }) => (
          <PriorityPicker task={{ priority: props.priority }} onApply={apply(close)} {...picker} />
        )}
      </PickerPill>
      <PickerPill
        name="Assignee"
        triggerLabel={`Assignee: ${assigneeLabel ?? 'Unassigned'}`}
        icon={<Icon icon={CircleUser} size={14} className="text-fg-3" />}
        text={props.assignee === null ? 'Assignee' : (assigneeLabel ?? 'Unassigned')}
        empty={props.assignee === null}
        error={errors['/assignee_id']}
      >
        {({ close, ...picker }) => (
          <AssigneeList
            task={{ assignee_id: props.assignee }}
            viewer={viewer}
            knownPeople={props.seen.flatMap((id) => (id ? [{ id }] : []))}
            onApply={apply(close)}
            {...picker}
          />
        )}
      </PickerPill>
      <PickerPill
        name="Type"
        triggerLabel={`Type: ${typeLabel}`}
        icon={<Icon icon={Shapes} size={14} className="text-fg-3" />}
        text={typeLabel}
        error={errors['/type']}
      >
        {({ close, ...picker }) => (
          <TypePicker task={{ type: props.typeKey }} onApply={apply(close)} {...picker} />
        )}
      </PickerPill>
      <PickerPill
        name="Tags"
        triggerLabel={`Tags: ${props.tags.length ? props.tags.join(', ') : 'none'}`}
        icon={<Icon icon={Tag} size={14} className="text-fg-3" />}
        text={
          props.tags.length
            ? props.tags.length === 1
              ? (props.tags[0] ?? '')
              : `${props.tags[0] ?? ''} +${String(props.tags.length - 1)}`
            : 'Tags'
        }
        empty={props.tags.length === 0}
        error={errors['/labels']}
        keepOpen
      >
        {({ close, ...picker }) => (
          <TagsPicker task={{ labels }} onApply={apply(close)} {...picker} />
        )}
      </PickerPill>
      <PickerPill
        name="More properties"
        triggerLabel={`More properties${props.due ? `, due ${formatCalendarDate(props.due)}` : ''}`}
        icon={<Icon icon={Ellipsis} size={14} className="text-fg-3" />}
        text={props.due ? formatCalendarDate(props.due) : undefined}
        error={errors['/due_date']}
      >
        {({ close, ...picker }) => (
          <DuePicker
            task={{ due_date: props.due }}
            zone={zone}
            onApply={apply(close)}
            {...picker}
          />
        )}
      </PickerPill>
    </div>
  );
}

export type QueuedStatus = 'queued' | 'uploading' | 'failed';
export interface QueuedFile {
  id: string;
  file: File;
  status: QueuedStatus;
  error?: string | undefined;
}

function formatSize(bytes: number): string {
  if (bytes < 1024) return `${String(bytes)} B`;
  const divisor = bytes < 1024 ** 2 ? 1024 : 1024 ** 2;
  return `${new Intl.NumberFormat('en-US', { maximumFractionDigits: 1 }).format(bytes / divisor)} ${divisor === 1024 ? 'KB' : 'MB'}`;
}

/** The files waiting for the new task: removable chips, a failed one with its own retry. */
export function AttachmentChips({
  files,
  disabled,
  onRemove,
  onRetry,
}: {
  files: readonly QueuedFile[];
  disabled: boolean;
  onRemove: (id: string) => void;
  onRetry: (id: string) => void;
}) {
  if (files.length === 0) return null;
  return (
    <ul aria-label="Attachments to upload" className="flex flex-wrap gap-1.5">
      {files.map((item) => (
        <li
          key={item.id}
          className="flex min-w-0 max-w-full items-center gap-1.5 rounded-sm border border-line px-2 py-0.5 text-sm"
        >
          <Icon icon={Paperclip} size={12} className="shrink-0 text-fg-3" />
          <span className="min-w-0 truncate">{item.file.name}</span>
          <span className="shrink-0 text-xs text-fg-3">{formatSize(item.file.size)}</span>
          {item.status === 'uploading' ? (
            <span role="status" className="text-xs text-fg-2">
              Uploading…
            </span>
          ) : null}
          {item.status === 'failed' ? (
            <>
              <span role="alert" className="text-xs text-bad-ink">
                {item.error ?? 'Upload failed.'}
              </span>
              <Button
                size="sm"
                disabled={disabled}
                aria-label={`Retry upload of ${item.file.name}`}
                onClick={() => {
                  onRetry(item.id);
                }}
              >
                Retry
              </Button>
            </>
          ) : null}
          {item.status === 'queued' ? (
            <Button
              variant="ghost"
              size="icon-sm"
              disabled={disabled}
              aria-label={`Remove ${item.file.name}`}
              onClick={() => {
                onRemove(item.id);
              }}
            >
              <Icon icon={X} size={12} />
            </Button>
          ) : null}
        </li>
      ))}
    </ul>
  );
}
