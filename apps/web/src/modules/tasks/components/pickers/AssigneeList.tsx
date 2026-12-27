import { useAllPeople, usePeopleLookup } from '@/shell/sdk';
import { useMemo } from 'react';
import { peopleOptions, type Person } from '../../model/people';
import type { TaskSummary } from '../../types';
import { NONE, type PickerBaseProps } from './picker-types';
import { PickerList, type PickerOption } from '@wrapt/ui';
import { useGuardedApply } from './use-guarded-apply';

export interface AssigneeListProps extends PickerBaseProps {
  task: Pick<TaskSummary, 'assignee_id'>;
  viewer: Person;
  /** People seen on loaded rows, so their names show before the directory loads. */
  knownPeople?: readonly { id: string }[] | undefined;
}

/**
 * "No assignee" first, then you (labelled Me, found by your name too), then everyone else.
 * The directory fills in people nobody has seen yet; ids never show.
 */
export function AssigneeList({
  task,
  viewer,
  knownPeople = [],
  onApply,
  focusOnOpen,
  onBack,
  onEscape,
}: AssigneeListProps) {
  const { apply, notice } = useGuardedApply(onApply);
  const directory = useAllPeople();
  const everyone = directory.data;
  const ids = [
    ...knownPeople.map((p) => p.id),
    ...(everyone ?? []).map((p) => p.id),
    task.assignee_id,
  ];
  const { people } = usePeopleLookup(ids);
  const idKey = ids.join('|');
  const options = useMemo<PickerOption[]>(
    () =>
      peopleOptions(viewer, ids, people).map((person) =>
        person.id === null
          ? { value: NONE, label: 'No assignee', keywords: 'unassigned' }
          : {
              value: person.id,
              label: person.label,
              ...(person.id === viewer.id ? { keywords: viewer.name } : {}),
            },
      ),
    // eslint-disable-next-line react-hooks/exhaustive-deps -- idKey stands for ids
    [viewer, idKey, people],
  );
  return (
    <PickerList
      label="Assign to…"
      options={options}
      selected={[task.assignee_id ?? NONE]}
      focusOnOpen={focusOnOpen}
      onBack={onBack}
      onEscape={onEscape}
      onPick={(value) => {
        apply({ assignee_id: value === NONE ? null : value });
      }}
      footer={notice}
    />
  );
}
