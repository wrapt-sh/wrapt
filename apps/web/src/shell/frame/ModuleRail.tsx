import { Icon, Logo } from '@wrapt/ui';
import { useRouterState } from '@tanstack/react-router';
import { Circle, Inbox, PanelsTopLeft, Search } from 'lucide-react';
import { useNavModel } from '@/shell/nav/use-nav';
import type { NavItem } from '@/shell/nav/model';
import { panelPath, usePluginPanels, type PluginPanelEntry } from '@/shell/plugins/panel/panels';
import { ProjectSwitcher } from '@/shell/projects/ProjectSwitcher';
import { preloadPalette } from '@/shell/palette/preload';
import { usePaletteStore } from '@/shell/palette/store';
import { useShellServices } from '@/shell/services';
import { useStatus } from '@/shell/system/status-store';
import { AccountMenu } from './AccountMenu';
import { iconFor } from './icons';
import { ModelLink } from './ModelLink';
import { RAIL_DOT, RAIL_ITEM, RailTip } from './RailItem';
import { railModel } from './rail-model';
import { SlotBoundary } from './SlotBoundary';
import { useInboxCounts } from './use-inbox-counts';

/**
 * Environments people work in for real: production, and a Wrapt on one's own computer or server
 * (`selfhost`, ADR-0116). They show the mark only.
 */
const REAL = new Set(['production', 'selfhost']);

/** The brand text: "Wrapt" for real work or when unknown, otherwise the environment's name. */
export function logoLabel(environment: string | undefined): string {
  if (environment === undefined || environment === '' || REAL.has(environment)) return 'Wrapt';
  if (environment === 'development') return 'Dev';
  return environment.charAt(0).toUpperCase() + environment.slice(1);
}

function ModuleLink({ item, current }: { item: NavItem; current: boolean }) {
  return (
    <RailTip tip={item.label}>
      <ModelLink to={item.to} current={current} aria-label={item.label} className={RAIL_ITEM}>
        <Icon icon={iconFor(item.icon) ?? Circle} size={17} />
        {/* The text keeps the link's content equal to its name; the sr-only span is not read twice. */}
        <span className="sr-only">{item.label}</span>
        {item.Indicator && (
          <span className={RAIL_DOT}>
            <SlotBoundary>
              <item.Indicator />
            </SlotBoundary>
          </span>
        )}
      </ModelLink>
    </RailTip>
  );
}

/** A panel of an enabled service plugin, after the modules (mockup: a `.rail-btn` per panel). */
function PanelLink({ panel, current }: { panel: PluginPanelEntry; current: boolean }) {
  return (
    <RailTip tip={panel.title}>
      <ModelLink
        to={panelPath(panel)}
        current={current}
        aria-label={panel.title}
        className={RAIL_ITEM}
      >
        <Icon icon={PanelsTopLeft} size={17} />
        <span className="sr-only">{panel.title}</span>
      </ModelLink>
    </RailTip>
  );
}

/**
 * The module rail (UR1; mockup `.gbar`, 52 px): brand mark, project switcher, search, the
 * modules, then the status items, Inbox and the account control. It replaces the top menu (PRD-00
 * SHL-FR-01) and is the page's one `banner` landmark. It is as tall as the viewport and sticky;
 * only the modules list scrolls when the window is short (`min-h-0 overflow-y-auto`), so every
 * other control stays reachable. There is no Review button: the owner removed it on 2026-10-24;
 * the review queue is reached through the Inbox's Review tab and Home's "Needs you".
 */
export function ModuleRail() {
  const { platform } = useShellServices();
  const counts = useInboxCounts();
  const unread = counts?.unread ?? 0;
  const nav = useNavModel();
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  const openPalette = usePaletteStore((s) => s.openPalette);
  const active = nav.activeTop(pathname);
  const label = logoLabel(useStatus().environment?.name);
  const named = label !== 'Wrapt';
  const { core, others, separator } = railModel(nav.top);
  const panels = usePluginPanels();
  const inboxCurrent = pathname === '/inbox' || pathname.startsWith('/inbox/');
  const inboxName = unread > 0 ? `Inbox, ${String(unread)} unread` : 'Inbox';
  const shortcut = platform === 'mac' ? '⌘K' : 'Ctrl K';
  return (
    <header className="sticky top-0 z-30 flex h-screen w-[52px] flex-none flex-col items-center gap-0.5 bg-chrome pt-3 pb-2.5">
      <RailTip tip={named ? `${label} (Wrapt)` : 'Wrapt'}>
        <ModelLink
          to="/"
          current={false}
          aria-label={named ? `${label} (Wrapt)` : undefined}
          className="mb-2.5 flex flex-none flex-col items-center gap-0.5 rounded-md text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent"
        >
          <Logo size={28} />
          <b className={named ? 'text-[9px] leading-none font-semibold text-fg-2' : 'sr-only'}>
            {label}
          </b>
        </ModelLink>
      </RailTip>
      <ProjectSwitcher />
      <RailTip
        tip={
          <>
            Search <span className="ml-1.5 opacity-70">{shortcut}</span>
          </>
        }
      >
        <button
          type="button"
          aria-label="Search"
          aria-keyshortcuts={platform === 'mac' ? 'Meta+K' : 'Control+K'}
          onPointerEnter={preloadPalette}
          onFocus={preloadPalette}
          onClick={(event) => {
            openPalette(event.currentTarget);
          }}
          className={RAIL_ITEM}
        >
          <Icon icon={Search} size={17} />
        </button>
      </RailTip>
      <nav
        aria-label="Modules"
        className="flex min-h-0 flex-col items-center gap-0.5 overflow-y-auto px-1 py-0.5 [scrollbar-width:none]"
      >
        {/* Links sit directly in the nav, as in the mockup: a separator is not a list item. */}
        {core.map((item) => (
          <ModuleLink key={item.id} item={item} current={active?.id === item.id} />
        ))}
        {separator && <span role="separator" className="my-[7px] h-px w-[18px] bg-line-2" />}
        {others.map((item) => (
          <ModuleLink key={item.id} item={item} current={active?.id === item.id} />
        ))}
        {panels.map((panel) => (
          <PanelLink
            key={`${panel.plugin}/${panel.id}`}
            panel={panel}
            current={pathname === panelPath(panel)}
          />
        ))}
      </nav>
      <span aria-hidden="true" className="min-h-2 flex-1" />
      {nav.statusItems.length > 0 && (
        <div
          data-rail="status"
          className="flex w-full flex-none flex-col items-center gap-1 overflow-hidden px-0.5 text-center text-2xs text-fg-2 [overflow-wrap:anywhere]"
        >
          {nav.statusItems.map(({ key, Item }) => (
            <SlotBoundary key={key}>
              <Item />
            </SlotBoundary>
          ))}
        </div>
      )}
      <RailTip tip="Inbox">
        <ModelLink to="/inbox" current={inboxCurrent} aria-label={inboxName} className={RAIL_ITEM}>
          <Icon icon={Inbox} size={17} />
          {unread > 0 && (
            <span className="absolute top-0.5 right-0.5 min-w-4 rounded-full bg-primary px-1 text-center text-2xs leading-4 font-medium text-on-primary tabular-nums">
              {unread}
            </span>
          )}
        </ModelLink>
      </RailTip>
      <AccountMenu />
    </header>
  );
}
