import { Avatar, type AvatarProps } from '@wrapt/ui';
import { AvatarPlaceholder } from './AvatarPlaceholder';
import { usePersonRecord } from './use-people';

export type PersonAvatarProps = Pick<AvatarProps, 'size' | 'shape' | 'className'> & {
  /**
   * The tooltip from the person's name, which then also names the avatar for assistive
   * technology; the name alone without it.
   */
  describe?: (name: string) => string;
} & (
    | { userId: string | null | undefined; handle?: never }
    /** By handle (`@mo`), where only that is known: the console's viewers (OS5c-3). */
    | { handle: string; userId?: never }
  );

/** Task assignees share directory visibility, freshness and id-based hues with person chips. */
export function PersonAvatar({ userId, handle, describe, ...props }: PersonAvatarProps) {
  const { person, isLoading } = usePersonRecord(
    handle !== undefined ? { handle } : { id: userId ?? '' },
  );
  if (userId == null && handle === undefined) return null;
  if (person) {
    const title = describe ? describe(person.display_name) : person.display_name;
    return (
      <Avatar
        {...props}
        name={person.display_name}
        seed={person.id}
        title={title}
        {...(describe ? { label: title } : {})}
      />
    );
  }
  return (
    <AvatarPlaceholder
      {...props}
      unknown={person === null}
      {...(!isLoading && person !== null ? { title: 'Name unavailable' } : {})}
    />
  );
}
