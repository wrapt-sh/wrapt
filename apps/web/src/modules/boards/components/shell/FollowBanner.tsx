import { Avatar, Button, Kbd } from '@wrapt/ui';
import type { CSSProperties } from 'react';
import type { BoardUi } from '../../canvas/board-ui';
import { usePresence } from '../../canvas/Cursors';
import { followOf, useFollowing } from '../../canvas/follow-hooks';

/**
 * "Following Maya, Stop, Esc" (mockup `.bd-follow`): centred at the top of the canvas while the
 * view mirrors another person. A status region, so it is announced when it appears.
 */
export function FollowBanner({ ui }: { ui: BoardUi }) {
  const following = useFollowing(ui);
  const peers = usePresence(ui);
  if (following === null) return null;
  const peer = peers.find((candidate) => candidate.userId === following);
  if (!peer) return null;
  const first = peer.name.split(' ')[0] ?? peer.name;
  return (
    <div
      role="status"
      data-slot="follow-banner"
      className="bd-follow absolute top-3 left-1/2 z-[12] flex -translate-x-1/2 items-center gap-2 rounded-full border border-(--c) bg-surface py-1 pr-1.5 pl-2 text-[12.5px] shadow-[var(--shadow)]"
      style={
        {
          '--h': String(peer.hue),
          '--c': `oklch(0.6 0.16 ${String(peer.hue)})`, // color-check-ignore: a person's colour is a hue picked at runtime, as in the mockup
        } as CSSProperties
      }
    >
      <Avatar name={peer.name} seed={peer.userId} />
      <span>
        Following <b className="font-semibold">{first}</b>
      </span>
      <span aria-hidden="true" className="text-fg-3">
        ·
      </span>
      <Button
        variant="ghost"
        size="sm"
        className="h-6 px-2"
        onClick={() => {
          followOf(ui).stop();
        }}
      >
        Stop
      </Button>
      <Kbd className="ml-0.5">Esc</Kbd>
    </div>
  );
}
