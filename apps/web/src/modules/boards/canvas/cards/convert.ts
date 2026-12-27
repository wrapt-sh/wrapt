import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import type { BoardItem } from '@wrapt/board-engine';
import { currentProjectSlug, moduleRequest } from '@/shell/sdk';

/** A task title is 1 to 255 characters after trimming (`CreateTask.title`). */
export const TASK_TITLE_MAX = 255;

export interface TaskDraft {
  title: string;
  description: string;
}

/** Convert to task is offered for stickies and cards (not for shapes, images or Wrapt cards). */
export function canConvertToTask(item: BoardItem | undefined): item is BoardItem {
  return item !== undefined && (item.t === 'sticky' || item.t === 'card') && !item.lock;
}

/**
 * What the dialog starts with: the item's text becomes the title (its first line) and the rest the
 * description. A card with its own title keeps that as the title and its text (or, without text, its `d.body`)
 * as the description.
 */
export function taskDraft(item: BoardItem): TaskDraft {
  const body = item.t === 'card' ? item.d['body'] : undefined;
  const text = item.text.trim() || (typeof body === 'string' ? body.trim() : '');
  const own = item.t === 'card' ? item.d['title'] : undefined;
  if (typeof own === 'string' && own.trim() !== '') {
    return { title: own.trim().slice(0, TASK_TITLE_MAX), description: text };
  }
  const lines = text.split('\n');
  const first = (lines[0] ?? '').trim();
  const rest = lines.slice(1).join('\n').trim();
  if (first.length <= TASK_TITLE_MAX) return { title: first, description: rest };
  // A long first line: its start is the title and the whole text stays in the description.
  return { title: first.slice(0, TASK_TITLE_MAX).trim(), description: text };
}

/** What `POST /api/v1/tasks` is sent: the board is the source and the item the anchor. */
export interface ConvertTaskBody {
  title: string;
  description_md?: string;
  source: { ref: string; anchor: string };
}

export function convertTaskBody(
  boardKey: string,
  itemId: string,
  draft: TaskDraft,
): ConvertTaskBody {
  const description = draft.description.trim();
  return {
    title: draft.title.trim(),
    ...(description === '' ? {} : { description_md: description }),
    source: { ref: boardKey, anchor: `#${itemId}` },
  };
}

/** The part of the created task the board uses. */
export interface CreatedTask {
  key: string;
  title: string;
}

/** `POST /api/v1/tasks` with the dialog's `Idempotency-Key`, so a repeated send is one task. */
export async function createTaskFromItem(
  boardKey: string,
  itemId: string,
  draft: TaskDraft,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<CreatedTask> {
  const project = currentProjectSlug();
  return unwrap(
    await moduleRequest<CreatedTask>('POST', '/api/v1/tasks', {
      body: convertTaskBody(boardKey, itemId, draft),
      ...(project === undefined ? {} : { query: { project } }),
      idempotencyKey,
    }),
  );
}
