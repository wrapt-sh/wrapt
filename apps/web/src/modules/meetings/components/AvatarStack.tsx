import { Avatar, cn } from '@wrapt/ui';
/** The least a dot needs of a person: the list's people and the participants both fit. */
interface Who {
  name: string;
  external: boolean;
  user_id?: string | null | undefined;
}

/** The outside variant of the mockup's `.av.ext`: quiet grey, no hue. */
const EXTERNAL = 'bg-sunken! text-fg-2! shadow-[inset_0_0_0_1px_var(--line-2)]';

/** One person's initials; people outside the company are the quiet variant. */
export function PersonDot({ person, size = 'sm' }: { person: Who; size?: 'sm' | 'lg' }) {
  return (
    <span className="inline-flex" {...(person.external ? { 'data-external': '' } : {})}>
      <Avatar
        name={person.name}
        seed={person.user_id ?? person.name}
        size={size}
        title={person.name}
        className={cn(person.external && EXTERNAL)}
      />
    </span>
  );
}

/** Up to four people, overlapped (the mockup's `avs`). The names are in the details rail. */
export function AvatarStack({ people, max = 4 }: { people: readonly Who[]; max?: number }) {
  return (
    <span className="inline-flex">
      {people.slice(0, max).map((p, i) => (
        <span
          key={`${p.name}-${String(i)}`}
          {...(p.external ? { 'data-external': '' } : {})}
          className={cn('inline-flex rounded-full ring-2 ring-surface', i > 0 && '-ml-[3px]')}
        >
          <Avatar
            name={p.name}
            seed={p.user_id ?? p.name}
            title={p.name}
            className={cn(p.external && EXTERNAL)}
          />
        </span>
      ))}
    </span>
  );
}
