/**
 * Seeds a task-list snapshot the way the Tasks module stores it (tests and stories sit outside
 * `src/modules`, so they write the documented `sessionStorage` slot instead of importing it).
 */
export function seedTaskContext(context: {
  keys: readonly string[];
  layout: 'board' | 'list';
  label: string;
}): string {
  const id = `seed${Math.random().toString(36).slice(2, 8)}`;
  sessionStorage.setItem(`wrapt.tasks.context.${id}`, JSON.stringify(context));
  sessionStorage.setItem('wrapt.tasks.context.index', JSON.stringify([id]));
  return id;
}
