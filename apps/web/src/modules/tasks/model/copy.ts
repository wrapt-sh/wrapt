import { branchName } from './branch';
import type { CreateTask, Task, TaskSummary } from '../types';

/** A task as the list or the detail returns it; only the detail carries the description. */
type Copyable = TaskSummary | Task;

export interface CopyNames {
  assignee?: string | undefined;
}

const description = (task: Copyable): string =>
  'description_md' in task ? task.description_md.trim() : '';

/** Absolute `/tasks/{key}` URL for an origin such as `https://wrapt.example`. */
export function taskUrl(key: string, origin: string): string {
  return `${origin.replace(/\/+$/, '')}/tasks/${encodeURIComponent(key)}`;
}

export const copyId = (task: Pick<Copyable, 'key'>): string => task.key;
export const copyTitle = (task: Pick<Copyable, 'title'>): string => task.title;

const escapeMarkdown = (text: string): string => text.replace(/([\\[\]])/g, '\\$1');
const escapeHtml = (text: string): string =>
  text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');

/** Markdown link `[T-1 Title](url)`; brackets in the title are escaped. */
export function copyTitleAsLink(task: Pick<Copyable, 'key' | 'title'>, url: string): string {
  return `[${escapeMarkdown(`${task.key} ${task.title}`)}](${url})`;
}

/** The same link as an HTML anchor, for the `text/html` flavour of the clipboard. */
export function copyTitleAsHtmlLink(task: Pick<Copyable, 'key' | 'title'>, url: string): string {
  return `<a href="${escapeHtml(url)}">${escapeHtml(`${task.key} ${task.title}`)}</a>`;
}

export const copyBranchName = (task: Pick<Copyable, 'key' | 'title'>): string =>
  branchName(task.key, task.title);

export function copyAsMarkdown(task: Copyable, url: string, names: CopyNames = {}): string {
  const fields: string[] = [`- Status: ${task.status}`, `- Priority: ${task.priority}`];
  if (names.assignee) fields.push(`- Assignee: ${names.assignee}`);
  if (task.labels.length > 0) fields.push(`- Tags: ${task.labels.map((l) => l.name).join(', ')}`);
  if (task.due_date) fields.push(`- Due: ${task.due_date}`);
  fields.push(`- URL: ${url}`);
  const body = description(task);
  return [`# ${task.key} ${task.title}`, '', fields.join('\n'), ...(body ? ['', body] : [])].join(
    '\n',
  );
}

/** Text to paste into an agent: the task, and an instruction to read it rather than guess. */
export function copyAsPrompt(task: Copyable, url: string): string {
  const body = description(task);
  return [
    `Task ${task.key}: ${task.title}`,
    `URL: ${url}`,
    `Status: ${task.status}`,
    ...(body ? ['', 'Description:', body] : []),
    '',
    'Read the full task (comments, relations, attachments) through the wrapt CLI or the MCP tools',
    'before you start. Do not guess what is missing; ask if the task does not say.',
  ].join('\n');
}

/**
 * The only fields a copy carries. Everything else (idempotency_key, source, ai_provenance, status,
 * assignee, ids, version, rank) is left out on purpose: reusing a producer's idempotency key makes
 * the server return the original task instead of creating the copy.
 */
export const COPY_BODY_KEYS = [
  'title',
  'description_md',
  'type',
  'priority',
  'parent',
  'due_date',
  'labels',
  'visibility',
] as const;

export function makeCopyBody(task: Task): CreateTask {
  return {
    title: `Copy of ${task.title}`,
    description_md: task.description_md,
    type: task.type,
    priority: task.priority,
    ...(task.parent ? { parent: task.parent } : {}),
    ...(task.due_date ? { due_date: task.due_date } : {}),
    labels: task.labels.map((label) => label.name),
    visibility: task.visibility,
  };
}
