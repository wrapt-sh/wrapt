import { PersonAvatar, usePerson } from '@/shell/sdk';

/** Give the directory's decorative avatar an accessible name on task cards and rows. */
export function TaskAssignee({ assigneeId }: { assigneeId: string | null | undefined }) {
  const { person, isLoading, isError } = usePerson(assigneeId);
  if (!assigneeId) return null;
  const name = isError
    ? 'Name unavailable'
    : person
      ? person.display_name
      : isLoading
        ? 'Loading name'
        : 'Unknown person';
  return (
    <span role="img" aria-label={name} title={name} className="inline-flex size-5 shrink-0">
      <PersonAvatar userId={assigneeId} size="sm" />
    </span>
  );
}
