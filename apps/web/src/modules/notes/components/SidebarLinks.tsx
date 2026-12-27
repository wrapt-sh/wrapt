import { Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link, useNavigate } from '@tanstack/react-router';
import { Library, SquarePen, Trash2, type LucideIcon } from 'lucide-react';
import { useNoteActions } from '../actions';
import { spacesQuery } from '../requests';
import { isTeamspace } from '../tree-model';
import { canEdit } from './access';
import { SIDEBAR_LINK } from './Recents';

/*
 * The plain rows of the Notes sidebar: New page and Library above the sections, Trash below them
 * (NTS-FR-06; mockup `.nsb-top`, `.nsb-foot`). On a phone they are the strip's icons.
 */

const ROW = `${SIDEBAR_LINK} text-left max-md:h-11 max-md:w-11 max-md:justify-center max-md:px-0 aria-[current=page]:bg-surface aria-[current=page]:text-fg aria-[current=page]:shadow-[inset_0_0_0_1px_var(--line)] disabled:opacity-50 disabled:hover:bg-transparent`;

function Line({ icon, label }: { icon: LucideIcon; label: string }) {
  return (
    <>
      <span className="grid shrink-0 text-fg-2">
        <Icon icon={icon} size={16} />
      </span>
      <span className="max-md:sr-only">{label}</span>
    </>
  );
}

/**
 * "New page" makes the page in the person's private space and opens it, ready for its title
 * (plan D4): nobody else sees a page before she decides where it belongs. Without a private space
 * she can write to, the new-page dialog asks for a teamspace; without any place it is disabled.
 */
export function NewPageButton() {
  const navigate = useNavigate();
  const actions = useNoteActions();
  const spaces = useQuery(spacesQuery());
  const places = (spaces.data?.items ?? []).filter((space) => canEdit(space.my_role));
  const own = places.find((space) => !isTeamspace(space));
  const nowhere = spaces.isSuccess && places.length === 0;
  const reason = actions.writeState.label ?? (nowhere ? 'You cannot add pages here.' : null);
  return (
    <button
      type="button"
      className={ROW}
      disabled={actions.writeState.disabled || nowhere || actions.createPending}
      title={reason ?? (own ? 'New page in Private' : 'New page')}
      onClick={() => {
        if (own) actions.createPage({ space_id: own.id, title: 'Untitled' });
        else void navigate({ to: '/notes', search: { new: true } });
      }}
    >
      <Line icon={SquarePen} label="New page" />
    </button>
  );
}

export function LibraryLink() {
  return (
    <Link
      to="/notes/library"
      activeOptions={{ includeSearch: false }}
      className={ROW}
      title="Library"
    >
      <Line icon={Library} label="Library" />
    </Link>
  );
}

export function TrashLink() {
  return (
    <Link to="/notes/trash" className={ROW} title="Trash">
      <Line icon={Trash2} label="Trash" />
    </Link>
  );
}
