import { Button, Icon } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { Link as LinkIcon } from 'lucide-react';
import { Fragment, type ReactNode } from 'react';
import { usePeopleLookup } from '@/shell/sdk';
import { placeName } from '../sharing';
import type { Note } from '../types';
import { AccessButton } from './AccessButton';
import { copyPageLink } from './copy-link';
import { formatWhen, relativeWhen } from './format';

/**
 * The page bar (mockup `.page-bar`, UI5 D12): sticky, 44 px, no border. Breadcrumbs and the access
 * button on the left; "Edited …", Share, Copy link and the page menu on the right. The access button
 * and Share open the Share dialog (`onShare`, NTS-FR-91). `status` holds
 * the save indicator and "Editing now" (both empty when there is nothing to say) and `menu` the
 * page menu button.
 */
export function PageBar({
  note,
  status,
  menu,
  trashed,
  onShare,
}: {
  note: Note;
  status: ReactNode;
  menu: ReactNode;
  trashed: boolean;
  onShare: () => void;
}) {
  const place = placeName(note);
  const { people } = usePeopleLookup([note.owner_id, note.updated_by.user_id]);
  const name = (id: string) => people.get(id)?.display_name ?? 'Unknown person';
  const owner = name(note.owner_id);
  const editor = name(note.updated_by.user_id);
  const editedTitle =
    `${formatWhen(note.updated_at)}. ${owner} owns this page` +
    (note.updated_by.user_id === note.owner_id ? '.' : `; last edited by ${editor}.`);
  return (
    <div
      data-slot="page-bar"
      className="sticky top-0 z-[4] flex h-11 flex-none items-center gap-3 bg-bg pr-3 pl-5 max-md:gap-2 max-md:pr-2 max-md:pl-3"
    >
      <div className="flex min-w-0 flex-1 items-center gap-1.5 overflow-hidden text-[13px] text-fg-3">
        <nav
          aria-label="Breadcrumbs"
          title={[place, ...note.breadcrumbs.map((c) => c.title), note.title].join(' / ')}
          className="flex min-w-0 items-center gap-1.5"
        >
          {/* On a phone only the parent crumb and the current page show; the nav's title has the full path. */}
          {[
            { key: null, title: place },
            ...note.breadcrumbs.map((c) => ({ key: c.key, title: c.title })),
          ].map((crumb, index, all) => {
            const hide = index < all.length - 1 ? 'max-md:hidden' : '';
            const link =
              crumb.key === null ? (
                <Link to="/notes" className={`shrink-0 hover:text-fg ${hide}`}>
                  {crumb.title}
                </Link>
              ) : (
                <Link
                  to="/notes/$key"
                  params={{ key: crumb.key }}
                  className={`max-w-40 truncate hover:text-fg max-md:max-w-[34vw] ${hide}`}
                >
                  {crumb.title}
                </Link>
              );
            return (
              <Fragment key={crumb.key ?? 'space'}>
                {link}
                <span aria-hidden="true" className={`text-line-2 ${hide}`}>
                  /
                </span>
              </Fragment>
            );
          })}
          <Link
            to="/notes/$key"
            params={{ key: note.key }}
            aria-current="page"
            className="min-w-0 truncate text-fg hover:text-fg"
          >
            {note.icon ? `${note.icon} ` : ''}
            {note.title}
          </Link>
        </nav>
        {!trashed && <AccessButton note={note} onClick={onShare} />}
      </div>
      <div className="ml-auto flex flex-none items-center gap-0.5">
        {status}
        <span
          title={editedTitle}
          className="mr-2 text-[12.5px] whitespace-nowrap text-fg-3 max-md:hidden"
        >
          {`Edited ${relativeWhen(note.updated_at)}`}
        </span>
        {!trashed && (
          <>
            <Button
              variant="ghost"
              size="sm"
              className="h-6 px-2 text-fg-2 max-md:hidden"
              aria-haspopup="dialog"
              onClick={onShare}
            >
              Share
            </Button>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={`Copy link to ${note.key}`}
              title="Copy link"
              className="size-6 min-w-0 text-fg-3 hover:text-fg"
              onClick={() => {
                copyPageLink(note.key);
              }}
            >
              <Icon icon={LinkIcon} size={14} />
            </Button>
            {menu}
          </>
        )}
      </div>
    </div>
  );
}
