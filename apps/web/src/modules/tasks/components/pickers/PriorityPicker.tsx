import { PickerList, PriorityGlyph, type PickerOption } from '@wrapt/ui';
import { priorityLabel } from '../../model/priority';
import type { Priority, TaskSummary } from '../../types';
import type { PickerBaseProps } from './picker-types';
import { useGuardedApply } from './use-guarded-apply';

export interface PriorityPickerProps extends PickerBaseProps {
  task: Pick<TaskSummary, 'priority'>;
}

/** Linear-style number keys: 0 is No priority, 1 Urgent … 4 Low. */
const ORDER: readonly Priority[] = ['none', 'urgent', 'high', 'medium', 'low'];

export const PRIORITY_OPTIONS: readonly PickerOption[] = ORDER.map((priority, number) => ({
  value: priority,
  label: priorityLabel(priority),
  icon: <PriorityGlyph priority={priority} label={priorityLabel(priority)} />,
  hint: String(number),
}));

/** The five priorities, picked with the mouse, Enter or the digit keys 0 to 4. */
export function PriorityPicker({
  task,
  onApply,
  focusOnOpen,
  onBack,
  onEscape,
}: PriorityPickerProps) {
  const { apply, notice } = useGuardedApply(onApply);
  return (
    <PickerList
      label="Change priority to…"
      options={PRIORITY_OPTIONS}
      selected={[task.priority]}
      numbered
      focusOnOpen={focusOnOpen}
      onBack={onBack}
      onEscape={onEscape}
      onPick={(value) => {
        apply({ priority: value as Priority });
      }}
      footer={notice}
    />
  );
}
