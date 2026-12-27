import { Avatar, cn } from '@wrapt/ui';
import { normaliseHandle } from './api';
import { PersonName, type PersonNameProps } from './PersonName';
import { usePersonRecord } from './use-people';

/** A name and decorative avatar; profiles have no route yet (ID2 D13). */
export function PersonChip(props: PersonNameProps) {
  const state = usePersonRecord(
    props.handle !== undefined ? { handle: props.handle } : { id: props.userId ?? '' },
  );
  return (
    <span
      title={
        state.person?.handle ??
        (props.handle !== undefined ? normaliseHandle(props.handle) : undefined)
      }
      className={cn('inline-flex items-center gap-[7px]', props.className)}
    >
      {state.person && (
        <Avatar
          name={state.person.display_name}
          seed={state.person.id}
          size="sm"
          title={state.person.display_name}
        />
      )}
      <PersonName {...props} />
    </span>
  );
}
