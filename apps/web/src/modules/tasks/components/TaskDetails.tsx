import { useState } from 'react';
import type { Person } from '../model/people';
import type { Json, Task, TaskType } from '../types';
import { DetailsFields, validateDetails, type FieldErrors } from './DetailsFields';

export function TaskDetails({
  task,
  type,
  viewer,
  seen,
  errors,
  disabled,
  onChange,
  rail = false,
}: {
  task: Task;
  type: TaskType;
  viewer: Person;
  seen: readonly (string | null | undefined)[];
  errors: FieldErrors;
  disabled: boolean;
  onChange: (key: string, value: Json) => void;
  /** In the task rail: under the type's name, with quiet controls. */
  rail?: boolean;
}) {
  const [local, setLocal] = useState<FieldErrors>({});
  return (
    <fieldset disabled={disabled} className="min-w-0">
      <legend className="sr-only">Task details</legend>
      <DetailsFields
        heading
        {...(rail ? { rail: type.label } : {})}
        fields={type.fields}
        values={task.custom}
        viewer={viewer}
        seen={seen}
        errors={{ ...errors, ...local }}
        onChange={(key, value) => {
          const error = validateDetails(type.fields, { ...task.custom, [key]: value })[
            `/custom/${key}`
          ];
          setLocal((previous) => {
            const next = Object.fromEntries(
              Object.entries(previous).filter(([pointer]) => pointer !== `/custom/${key}`),
            );
            return error ? { ...next, [`/custom/${key}`]: error } : next;
          });
          if (!error) onChange(key, value);
        }}
      />
    </fieldset>
  );
}
