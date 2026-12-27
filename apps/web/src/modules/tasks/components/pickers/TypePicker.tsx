import { useQuery } from '@tanstack/react-query';
import { typesQuery } from '../../api';
import { typeColor } from '../../model/type-color';
import type { TaskSummary } from '../../types';
import type { PickerBaseProps } from './picker-types';
import { PickerList } from '@wrapt/ui';
import { useGuardedApply } from './use-guarded-apply';

export interface TypePickerProps extends PickerBaseProps {
  task: Pick<TaskSummary, 'type'>;
}

/** The task types that are not archived, each with its colour dot. */
export function TypePicker({ task, onApply, focusOnOpen, onBack, onEscape }: TypePickerProps) {
  const { apply, notice } = useGuardedApply(onApply);
  const types = useQuery(typesQuery());
  const options = (types.data ?? [])
    .filter((t) => !t.archived_at)
    .map((t) => ({
      value: t.key,
      label: t.label,
      icon: <span className="size-2 rounded-full" style={{ backgroundColor: typeColor(t) }} />,
    }));
  return (
    <PickerList
      label="Change type to…"
      options={options}
      selected={[task.type]}
      focusOnOpen={focusOnOpen}
      onBack={onBack}
      onEscape={onEscape}
      emptyText={types.error ? types.error.message : 'No matches'}
      onPick={(type) => {
        apply({ type });
      }}
      footer={notice}
    />
  );
}
