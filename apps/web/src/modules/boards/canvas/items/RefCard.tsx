import { Icon } from '@wrapt/ui';
import { ListChecks, Lock } from 'lucide-react';
import { PersonName } from '@/shell/sdk';
import { cardDisplay, cardRef } from '../cards/card-display';
import { useCardEntity } from '../cards/ref-face';
import { cssColor } from '../item-style';
import { ItemBox, type ItemViewProps } from './Item';

const KIND_LABELS: Readonly<Record<string, string>> = {
  T: 'Task',
  N: 'Note',
  M: 'Meeting',
  TH: 'Thread',
  L: 'Loop',
  C: 'Company',
  D: 'Deal',
  P: 'Person',
  AB: 'A/B test',
};

const STATUS_LABELS: Readonly<Record<string, string>> = {
  suggested: 'Suggested',
  backlog: 'Backlog',
  todo: 'Todo',
  in_progress: 'In progress',
  in_review: 'In review',
  done: 'Done',
  canceled: 'Canceled',
};

const PRIORITY_LABELS: Readonly<Record<string, string>> = {
  urgent: 'Urgent',
  high: 'High',
  medium: 'Medium',
  low: 'Low',
};

/** The type of an entity from its key (`T-205` is a Task); the prefix when it is not known. */
export function kindLabel(ref: string): string {
  const prefix = ref.split('-')[0] ?? '';
  return KIND_LABELS[prefix] ?? prefix;
}

function text(record: Record<string, unknown>, field: string): string | undefined {
  const value = record[field];
  return typeof value === 'string' && value !== '' ? value : undefined;
}

const CARD =
  'bi-card flex flex-col gap-2 overflow-hidden rounded-lg border border-line-2 bg-surface px-3 py-2.5 shadow-sm';

/**
 * A Wrapt card (mockup `.bi-card` with a ref, BRD-FR-34): a live entity. A task shows its key,
 * title, owner, type, status and priority; the other entities show the key, title and type. The
 * text comes only from `cardDisplay`: a card the viewer cannot read says "Unavailable", with no
 * title and no key. A click opens the entity's drawer (the board UI handles it).
 */
export function RefCard(view: ItemViewProps) {
  const { item } = view;
  const ref = cardRef(item);
  const { resolved, data } = useCardEntity(ref);
  const face = cardDisplay(item, resolved);
  const box = {
    view,
    type: 'ref',
    className: CARD,
    style: { background: cssColor(item.s['fill'], 'var(--surface)') },
  } as const;
  if (!face.available) {
    const loading = face.state === 'loading';
    return (
      <ItemBox {...box} label={loading ? 'Wrapt card, loading' : 'Wrapt card, unavailable'}>
        <div className="bi-cs flex items-center gap-1.5 text-fg-3">
          <Icon icon={Lock} size={12} />
        </div>
        <div data-slot="card-title" className="bi-ct text-[13.5px]/[1.35] font-medium text-fg-2">
          {loading ? 'Loading…' : 'Unavailable'}
        </div>
      </ItemBox>
    );
  }
  const fields = typeof data === 'object' && data !== null ? (data as Record<string, unknown>) : {};
  const isTask = ref.startsWith('T-');
  const owner = text(fields, 'assignee_id');
  const status = text(fields, 'status');
  const priority = text(fields, 'priority');
  const type = isTask ? (text(fields, 'type') ?? kindLabel(ref)) : kindLabel(ref);
  return (
    <ItemBox {...box} label={`${kindLabel(ref)}: ${face.title}`}>
      <div className="bi-cs flex items-center gap-1.5">
        <Icon icon={ListChecks} size={14} className="text-fg-3" />
        <span className="font-mono text-[11px] text-fg-3">{ref}</span>
        <span className="flex-1" />
        {isTask && owner !== undefined && (
          <span data-slot="card-owner" className="max-w-[45%] truncate text-[11.5px] text-fg-2">
            <PersonName userId={owner} />
          </span>
        )}
      </div>
      <div data-slot="card-title" className="bi-ct text-[13.5px]/[1.35] font-medium text-fg">
        {face.title}
      </div>
      <div className="bi-cs flex items-center gap-1.5">
        <span className="tag inline-flex h-[18px] items-center rounded bg-sunken px-1.5 text-[11px] font-medium text-fg-2">
          {type}
        </span>
        {isTask && status !== undefined && (
          <span data-slot="card-status" className="text-[11.5px] text-fg-3">
            {STATUS_LABELS[status] ?? status}
          </span>
        )}
        {isTask && priority !== undefined && priority !== 'none' && (
          <span data-slot="card-priority" className="text-[11.5px] text-fg-3">
            {PRIORITY_LABELS[priority] ?? priority}
          </span>
        )}
      </div>
    </ItemBox>
  );
}
