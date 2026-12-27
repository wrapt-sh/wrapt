import { Avatar } from '@wrapt/ui';
import { normaliseHandle } from './api';
import { usePersonRecord } from './use-people';

/** Preserve what the author typed when the directory cannot resolve a visible person. */
export function MentionChip({ handle }: { handle: string }) {
  const { person } = usePersonRecord({ handle });
  return (
    <span
      title={normaliseHandle(handle)}
      className="inline-flex h-[22px] max-w-full items-center gap-1.5 rounded-sm border border-line-2 bg-surface px-[7px] align-middle text-sm leading-none text-fg"
    >
      {person && (
        <Avatar name={person.display_name} seed={person.id} size="sm" title={person.display_name} />
      )}
      <span>@{person?.display_name ?? handle.replace(/^@/, '')}</span>
    </span>
  );
}
