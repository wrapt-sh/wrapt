import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { labelsQuery } from '../../api';
import type { LabelRef, TaskSummary } from '../../types';
import type { PickerBaseProps } from './picker-types';
import { PickerList, type PickerOption } from '@wrapt/ui';
import { useGuardedApply } from './use-guarded-apply';

export interface TagsPickerProps extends PickerBaseProps {
  task: Pick<TaskSummary, 'labels'>;
  /** Members may create tags; default true. */
  canCreate?: boolean | undefined;
}

const CREATE = '__create__';

/**
 * A multi-select over the tag catalog. Each toggle applies at once, with the same fields and
 * `{ labels: names }` body as the dialog picker. Typing a name no tag has offers `Create tag "x"`.
 */
export function TagsPicker({
  task,
  canCreate = true,
  onApply,
  focusOnOpen,
  onBack,
  onEscape,
}: TagsPickerProps) {
  const { apply, notice } = useGuardedApply(onApply);
  const catalog = useQuery(labelsQuery());
  const fromTask = task.labels.map((l) => l.name);
  const [names, setNames] = useState(fromTask);
  const [query, setQuery] = useState('');
  const taskKey = fromTask.join('\u0000');
  const [seenKey, setSeenKey] = useState(taskKey);
  if (seenKey !== taskKey) {
    setSeenKey(taskKey);
    setNames(fromTask);
  }
  const tags = catalog.data ?? [];
  const typed = query.trim();
  const options: PickerOption[] = tags.map((tag) => ({
    value: tag.name,
    label: tag.name,
    icon: <span className="size-2 rounded-full" style={{ backgroundColor: tag.color }} />,
  }));
  if (canCreate && typed !== '' && !tags.some((t) => t.name.toLowerCase() === typed.toLowerCase()))
    options.push({ value: CREATE, label: `Create tag "${typed}"` });
  const commit = (next: string[]) => {
    setNames(next);
    const refs: LabelRef[] = next.map(
      (name) =>
        tags.find((l) => l.name === name) ??
        task.labels.find((l) => l.name === name) ?? {
          id: `pending:${name}`,
          name,
          color: 'var(--s1)',
        },
    );
    apply({ labels: refs }, { labels: next });
  };
  return (
    <PickerList
      label="Change tags…"
      options={options}
      selected={names}
      multi
      query={query}
      onQueryChange={setQuery}
      focusOnOpen={focusOnOpen}
      onBack={onBack}
      onEscape={onEscape}
      emptyText={catalog.error ? catalog.error.message : 'No matches'}
      onPick={(value) => {
        if (value === CREATE) {
          const exists = names.some((n) => n.toLowerCase() === typed.toLowerCase());
          commit(exists ? names : [...names, typed]);
          setQuery('');
          return;
        }
        commit(names.includes(value) ? names.filter((n) => n !== value) : [...names, value]);
      }}
      footer={notice}
    />
  );
}
