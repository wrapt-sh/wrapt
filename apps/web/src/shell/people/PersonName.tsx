import { cn } from '@wrapt/ui';
import { usePersonRecord } from './use-people';
import type { PersonKey } from './api';

export type PersonNameProps = (
  { userId: string | null | undefined; handle?: never } | { handle: string; userId?: never }
) & { actorKind?: string | undefined; className?: string | undefined };

function useName(key: PersonKey, actorKind?: string) {
  const state = usePersonRecord(key);
  const name = state.isError
    ? 'Name unavailable'
    : state.person
      ? state.person.display_name
      : state.isLoading
        ? 'Loading name'
        : 'Unknown person';
  return { ...state, name: actorKind === 'agent' ? `Agent for ${name}` : name };
}
export function usePersonName(userId: string | null | undefined, actorKind?: string) {
  return useName({ id: userId ?? '' }, actorKind);
}
/** Every actor name shares the directory's loading, visibility, inactive and error wording. */
export function PersonName({ userId, handle, actorKind, className }: PersonNameProps) {
  const state = useName(handle !== undefined ? { handle } : { id: userId ?? '' }, actorKind);
  if (state.isLoading)
    return (
      <span
        role="status"
        className={cn(
          'inline-block h-4 w-24 animate-pulse rounded-sm bg-sunken align-middle motion-reduce:animate-none',
          className,
        )}
      >
        <span className="sr-only">Loading name</span>
      </span>
    );
  return (
    <span className={className}>
      {state.name}
      {state.person?.active === false && (
        <>
          {' '}
          <span className="text-fg-3">(inactive)</span>
        </>
      )}
    </span>
  );
}
