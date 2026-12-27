import {
  Avatar,
  buttonVariants,
  cn,
  Icon,
  Popover,
  PopoverContent,
  PopoverTrigger,
} from '@wrapt/ui';
import { ChevronDown } from 'lucide-react';
import { useMemo, type CSSProperties } from 'react';
import type { BoardUi } from '../../canvas/board-ui';
import { usePresence } from '../../canvas/Cursors';
import { followOf, useFollowing } from '../../canvas/follow-hooks';
import { ViewerHistory } from './ViewerHistory';

/** The most faces the header shows; the rest are a "+n". */
export const MAX_FACES = 5;

interface Face {
  userId: string;
  name: string;
  hue?: number;
  /** An agent's presence: shown, never followed. */
  agent?: boolean;
}

function readSelf(ui: BoardUi): Face | null {
  const user: unknown = ui.session.awareness.getLocalState()?.['user'];
  if (typeof user !== 'object' || user === null) return null;
  const { id, name } = user as Record<string, unknown>;
  return typeof id === 'string' && typeof name === 'string' ? { userId: id, name } : null;
}

/**
 * The people on this board now (mockup `.avs`): the avatars in the header, you first, each person
 * once however many tabs they have open, with their names as titles and for screen readers.
 */
export function PresenceAvatars({ ui, boardKey }: { ui: BoardUi; boardKey?: string }) {
  const peers = usePresence(ui);
  const following = useFollowing(ui);
  // The local person is fixed for the session.
  const me = useMemo(() => readSelf(ui), [ui]);
  const faces: Face[] = [];
  if (me) faces.push(me);
  for (const peer of peers) {
    if (!faces.some((face) => face.userId === peer.userId)) {
      faces.push({ userId: peer.userId, name: peer.name, hue: peer.hue, agent: peer.agent });
    }
  }
  if (faces.length === 0) return null;
  const shown = faces.slice(0, MAX_FACES);
  const hidden = faces.length - shown.length;
  const list = (
    <ul
      data-slot="presence-avatars"
      aria-label="People on this board"
      className="avs mr-1.5 flex list-none items-center pl-1.5"
    >
      {shown.map((face, index) => {
        const isMe = index === 0 && me?.userId === face.userId;
        const followable = !isMe && face.userId !== me?.userId && face.agent !== true;
        const on = following === face.userId;
        const label = `${on ? 'Stop following' : 'Follow'} ${face.name}`;
        return (
          <li
            key={face.userId}
            title={isMe ? `${face.name} (you)` : face.name}
            className="-ml-1.5 flex rounded-full ring-2 ring-bg"
          >
            {followable ? (
              <button
                type="button"
                data-slot="follow-avatar"
                aria-pressed={on}
                aria-label={label}
                title={label}
                className={`bd-fav${on ? ' on' : ''} cursor-pointer rounded-full p-0 outline-none focus-visible:ring-2 focus-visible:ring-focus-ring`}
                style={
                  {
                    '--h': String(face.hue ?? 0),
                    '--c': `oklch(0.6 0.16 ${String(face.hue ?? 0)})`, // color-check-ignore: a person's colour is a hue picked at runtime, as in the mockup
                  } as CSSProperties
                }
                onClick={() => {
                  followOf(ui).toggle(face.userId, peers);
                }}
              >
                <Avatar
                  name={face.name}
                  seed={face.userId}
                  className={on ? 'ring-2 ring-(--c) ring-offset-1 ring-offset-bg' : ''}
                />
              </button>
            ) : (
              <Avatar name={face.name} seed={face.userId} />
            )}
            <span className="sr-only" {...(followable ? { 'aria-hidden': true } : {})}>
              {face.name}
            </span>
          </li>
        );
      })}
      {hidden > 0 && (
        <li
          title={faces
            .slice(MAX_FACES)
            .map((face) => face.name)
            .join(', ')}
          className="-ml-1.5 grid size-5 place-items-center rounded-full bg-sunken text-[9px] font-medium text-fg-2 ring-2 ring-bg"
        >
          +{hidden}
          <span className="sr-only">
            {faces
              .slice(MAX_FACES)
              .map((face) => face.name)
              .join(', ')}
          </span>
        </li>
      )}
    </ul>
  );
  if (boardKey === undefined) return list;
  return (
    <>
      {list}
      <Popover>
        <PopoverTrigger
          data-slot="viewer-history-trigger"
          aria-label="Viewer history"
          title="Viewer history"
          className={cn(
            buttonVariants({ variant: 'ghost', size: 'icon-sm' }),
            'mr-1.5 cursor-pointer',
          )}
        >
          <Icon icon={ChevronDown} size={14} />
        </PopoverTrigger>
        <PopoverContent align="end" aria-label="Viewers" className="w-66 p-3">
          <ViewerHistory boardKey={boardKey} />
        </PopoverContent>
      </Popover>
    </>
  );
}
