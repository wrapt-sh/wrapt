import { Button } from '@wrapt/ui';
import { useId } from 'react';
import { usePeopleLookup } from '@/shell/sdk';
import { peopleOptions, type Person } from '../model/people';
import { TaskSelect } from './TaskSelect';

export interface AssigneePickerProps {
  value: string | null;
  onChange: (userId: string | null) => void;
  viewer: Person;
  knownPeople: readonly { id: string; name?: string }[];
  label: string;
  disabled: boolean;
  variant?: 'buttons' | 'select';
  error?: string | undefined;
  namesOnly?: boolean;
}

// Keep the existing picker interactions; ID2 supplies labels for people seen on loaded tasks.
export function AssigneePicker(props: AssigneePickerProps) {
  return <LoadedAssigneePicker {...props} />;
}

function LoadedAssigneePicker({
  value,
  onChange,
  viewer,
  knownPeople,
  label,
  disabled,
  variant = 'buttons',
  error,
  namesOnly = false,
}: AssigneePickerProps) {
  const id = useId();
  const ids = [...knownPeople.map((person) => person.id), value];
  const { people } = usePeopleLookup(ids);
  const options = peopleOptions(viewer, ids, people).map((person) => ({
    ...person,
    label: namesOnly
      ? !person.id
        ? 'No assignee'
        : person.id === viewer.id
          ? viewer.name
          : person.label
      : person.label,
  }));
  if (variant === 'select') {
    return (
      <div role="group" aria-label={label} className="space-y-1.5">
        <label htmlFor={id} className="block text-sm font-medium text-fg-2">
          {label}
        </label>
        <TaskSelect
          id={id}
          label={label}
          value={value ?? ''}
          options={options.map((person) => ({ value: person.id ?? '', label: person.label }))}
          onChange={(userId) => {
            onChange(userId || null);
          }}
          disabled={disabled}
          error={error}
        />
        {error && (
          <p id={`${id}-error`} role="alert" className="text-sm text-bad-ink">
            {error}
          </p>
        )}
      </div>
    );
  }
  return (
    <div role="group" aria-label={label} className="flex flex-col gap-1">
      {options.map((person) => (
        <Button
          key={person.id ?? 'none'}
          variant="ghost"
          aria-pressed={value === person.id}
          disabled={disabled}
          onClick={() => {
            onChange(person.id);
          }}
        >
          {person.label}
        </Button>
      ))}
    </div>
  );
}
