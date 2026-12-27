import { PickerList, type PickerOption } from '@wrapt/ui';
import { useAllPeople, usePeopleLookup } from '@/shell/sdk';
import { useMemo } from 'react';
import { NONE, type PickerBaseProps } from './picker-types';

export interface OwnerPickerProps extends PickerBaseProps {
  ownerId: string | null | undefined;
  /** `null` is "Unassigned". */
  onPick: (id: string | null) => void;
  /** People seen on loaded rows, so their names show before the directory loads. */
  knownPeople?: readonly { id: string }[] | undefined;
}

/**
 * "Unassigned" first, then everyone the directory and the loaded rows know, by name; ids never
 * show.
 */
export function OwnerPicker({
  ownerId,
  onPick,
  knownPeople = [],
  focusOnOpen,
  onBack,
  onEscape,
}: OwnerPickerProps) {
  const directory = useAllPeople();
  const ids = [
    ...knownPeople.map((p) => p.id),
    ...(directory.data ?? []).map((p) => p.id),
    ownerId,
  ];
  const { people } = usePeopleLookup(ids);
  const idKey = ids.join('|');
  const options = useMemo<PickerOption[]>(
    () => [
      { value: NONE, label: 'Unassigned', keywords: 'no owner' },
      ...[...new Set(ids.filter((id): id is string => typeof id === 'string'))].map((id) => ({
        value: id,
        label: people.get(id)?.display_name ?? 'Unknown person',
      })),
    ],
    // eslint-disable-next-line react-hooks/exhaustive-deps -- idKey stands for ids
    [idKey, people],
  );
  return (
    <PickerList
      label="Change owner to…"
      options={options}
      selected={[ownerId ?? NONE]}
      focusOnOpen={focusOnOpen}
      onBack={onBack}
      onEscape={onEscape}
      onPick={(value) => {
        onPick(value === NONE ? null : value);
      }}
    />
  );
}
