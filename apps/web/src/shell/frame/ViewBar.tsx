import { Icon } from '@wrapt/ui';
import type { NavTab } from '@/shell/nav/model';
import { usePendingSetup } from '@/shell/plugin-setup/use-pending-setup';
import { iconFor } from './icons';
import { ModelLink } from './ModelLink';
import { SlotBoundary } from './SlotBoundary';
import { useViewInfo } from './view-info';
import { ViewBarTarget } from './ViewBarSlot';

/** Grey pill tabs (mockup `.tab`, UR1): 28 px, the active one on `--hover`, no border or shadow. */
const TAB =
  'inline-flex h-7 items-center rounded-sm px-2.25 text-md font-medium whitespace-nowrap text-fg-2 hover:bg-hover hover:text-fg data-[status=active]:bg-hover data-[status=active]:text-fg';

export interface ViewBarProps {
  title: string;
  /** An icon name for `iconFor` (a module's `icon` or a shell route's `staticData.icon`). */
  icon?: string | undefined;
  tabs?: readonly NavTab[];
  activeTab?: NavTab | undefined;
}

/**
 * The view bar (the mockup's `.topbar`, the head of the inset panel): the view's `h1` with its icon and, where the view
 * has them, its tabs. The `h1` is the target of focus on a route change (`data-view-heading`).
 */
export function ViewBar({ title, icon, tabs = [], activeTab }: ViewBarProps) {
  const glyph = iconFor(icon);
  return (
    <div className="flex min-h-bar items-center gap-2.5 overflow-x-auto border-b border-line bg-bg px-4 [scrollbar-width:none]">
      <h1
        tabIndex={-1}
        data-view-heading=""
        className="inline-flex items-center gap-2 text-[13.5px] font-semibold whitespace-nowrap"
      >
        {glyph && <Icon icon={glyph} className="text-fg-3" />}
        {title}
      </h1>
      {tabs.length > 0 && (
        <nav aria-label={`${title} sections`} className="px-1 py-1">
          <ul className="flex w-max items-center gap-1">
            {tabs.map((tab) => (
              <li key={tab.id}>
                <ModelLink
                  to={tab.to}
                  current={activeTab?.id === tab.id}
                  className={TAB}
                  data-actionable={tab.actionable ? 'true' : undefined}
                >
                  {tab.label}
                  {/* The name is the visible text ("Needs action 4"), so it matches what is
                      shown (WCAG 2.5.3). */}
                  {tab.count !== undefined && (
                    <>
                      {' '}
                      <span
                        className={`ml-1.5 font-mono text-[11px] tabular-nums ${tab.actionable ? 'text-accent-ink' : 'text-fg-2'}`}
                      >
                        {tab.count}
                      </span>
                    </>
                  )}
                  {/* A tab's own count (its `Count` slot, or the `navCount` of a module placed as a
                      tab): plain text in the same style as `count`; the span hides itself while
                      the slot renders nothing. */}
                  {tab.Count && (
                    <>
                      {' '}
                      <span className="ml-1.5 font-mono text-[11px] text-fg-2 tabular-nums empty:hidden">
                        <SlotBoundary>
                          <tab.Count />
                        </SlotBoundary>
                      </span>
                    </>
                  )}
                </ModelLink>
              </li>
            ))}
          </ul>
        </nav>
      )}
      <ViewBarTarget placement="tabs" />
      <span data-view-bar="spacer" className="min-w-2 flex-1" />
      <ViewBarTarget placement="end" />
    </div>
  );
}

/** The view bar for the current location. A module that is being set up has no tabs to go to yet. */
export function FrameViewBar() {
  const view = useViewInfo();
  const settingUp = usePendingSetup() !== null;
  return (
    <ViewBar
      title={view.title}
      icon={view.icon}
      tabs={settingUp ? [] : view.tabs}
      activeTab={view.activeTab}
    />
  );
}
