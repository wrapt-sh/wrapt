import { Icon } from '@wrapt/ui';
import { Circle, Ellipsis } from 'lucide-react';
import type { Ref } from 'react';
import { iconFor } from './icons';
import { ModelLink } from './ModelLink';
import type { PhoneEntry } from './phone-model';
import { SlotBoundary } from './SlotBoundary';

/** The tab's own look (mockup `.tb`): 44 px at least, the current one on `--rail-on`. */
const TAB =
  'relative m-1 mx-0.5 flex min-h-11 min-w-0 flex-1 flex-col items-center justify-center gap-0.5 rounded-[10px] text-fg-2 focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent active:bg-hover data-[status=active]:bg-rail-on data-[status=active]:text-fg';
const LABEL = 'text-[10.5px] leading-none font-medium';

export interface TabBarProps {
  tabs: readonly PhoneEntry[];
  /** The current page is a module of the More sheet. */
  moreCurrent: boolean;
  moreOpen: boolean;
  unread: number;
  onMore: () => void;
  moreRef: Ref<HTMLButtonElement>;
}

/**
 * The phone's bottom tab bar (OS3e; mockup `.tabbar`, `renderTabbar`): Home, Inbox, Tasks,
 * Threads and More, 56 px plus the bottom safe-area inset. It is the phone frame's one
 * "Primary" navigation landmark.
 */
export function TabBar({ tabs, moreCurrent, moreOpen, unread, onMore, moreRef }: TabBarProps) {
  return (
    <nav
      aria-label="Primary"
      className="fixed inset-x-0 bottom-0 z-35 flex h-[calc(56px+env(safe-area-inset-bottom,0px))] border-t border-line bg-chrome px-1 pb-[env(safe-area-inset-bottom,0px)]"
    >
      {tabs.map((tab) => {
        const inbox = tab.id === 'inbox';
        const name = inbox && unread > 0 ? `Inbox, ${String(unread)} unread` : undefined;
        return (
          <ModelLink
            key={tab.id}
            to={tab.to}
            current={tab.current}
            aria-label={name}
            className={TAB}
          >
            <span className="relative grid h-[22px] w-6 place-items-center">
              <Icon icon={iconFor(tab.icon) ?? Circle} size={20} />
              {inbox && unread > 0 && (
                <span
                  aria-hidden="true"
                  className="absolute -top-1 left-3 grid h-4 min-w-4 place-items-center rounded-full bg-bad px-1 text-[10px] leading-none font-semibold text-on-primary tabular-nums"
                >
                  {unread}
                </span>
              )}
              {tab.Indicator && (
                <span className="absolute -top-px right-0 flex">
                  <SlotBoundary>
                    <tab.Indicator />
                  </SlotBoundary>
                </span>
              )}
            </span>
            <span className={LABEL}>{tab.label}</span>
          </ModelLink>
        );
      })}
      <button
        ref={moreRef}
        type="button"
        aria-haspopup="dialog"
        aria-expanded={moreOpen}
        aria-current={moreCurrent ? 'page' : undefined}
        data-status={moreOpen || moreCurrent ? 'active' : undefined}
        onClick={onMore}
        className={TAB}
      >
        <span className="relative grid h-[22px] w-6 place-items-center">
          <Icon icon={Ellipsis} size={20} />
        </span>
        <span className={LABEL}>More</span>
      </button>
    </nav>
  );
}
