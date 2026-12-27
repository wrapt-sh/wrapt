import { Icon } from '@wrapt/ui';
import { ChevronDown, Globe, Lock, Users, type LucideIcon } from 'lucide-react';
import { isOwnPrivate } from '../sharing';
import type { Note, SpaceKind } from '../types';

const ACCESS: Record<SpaceKind, { label: string; icon: LucideIcon }> = {
  workspace: { label: 'Workspace', icon: Globe },
  restricted: { label: 'Restricted', icon: Lock },
  private: { label: 'Private', icon: Lock },
};

/**
 * Who can open the page, in a word: its space, and how many people have it through a share on top
 * (NTS-FR-91). Without a role in its space the person has it from somebody's share.
 */
export function accessOf(note: Pick<Note, 'space' | 'space_role' | 'share_count'>): {
  label: string;
  icon: LucideIcon;
} {
  const { label, icon } = ACCESS[note.space.kind];
  const people = String(note.share_count);
  if (note.space_role === null) return { label: 'Shared with you', icon: Users };
  if (note.share_count === 0) return { label, icon };
  if (isOwnPrivate(note)) return { label: `Shared with ${people}`, icon: Users };
  return { label: `${label} + ${people}`, icon };
}

/** The page bar's access button, which opens the Share dialog (mockup `.access`). */
export function AccessButton({
  note,
  onClick,
}: {
  note: Pick<Note, 'space' | 'space_role' | 'share_count'>;
  onClick: () => void;
}) {
  const { label, icon } = accessOf(note);
  return (
    <button
      type="button"
      title="Who can open this page"
      aria-haspopup="dialog"
      className="ml-1.5 inline-flex items-center gap-1 rounded-md px-1.5 py-[3px] text-[12.5px] whitespace-nowrap text-fg-3 hover:bg-hover hover:text-fg-2"
      onClick={onClick}
    >
      <Icon icon={icon} size={14} />
      {label}
      <Icon icon={ChevronDown} size={12} />
    </button>
  );
}
