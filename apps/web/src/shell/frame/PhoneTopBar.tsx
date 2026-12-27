import { Icon, Logo } from '@wrapt/ui';
import { Search } from 'lucide-react';
import { ProjectSwitcher } from '@/shell/projects/ProjectSwitcher';
import { preloadPalette } from '@/shell/palette/preload';
import { usePaletteStore } from '@/shell/palette/store';
import { useShellServices } from '@/shell/services';
import { useStatus } from '@/shell/system/status-store';
import { AccountMenu } from './AccountMenu';
import { ModelLink } from './ModelLink';
import { logoLabel } from './ModuleRail';

/**
 * The phone's top bar (OS3e; mockup `.gbar` under 768 px, 48 px): the brand mark, the project
 * switcher, Search and the account control. It is the frame's one `banner` landmark, as the rail
 * is on desktop. The modules live in the tab bar and the More sheet.
 */
export function PhoneTopBar() {
  const { platform } = useShellServices();
  const openPalette = usePaletteStore((s) => s.openPalette);
  const label = logoLabel(useStatus().environment?.name);
  const named = label !== 'Wrapt';
  return (
    <header className="flex h-12 min-h-12 flex-none items-center gap-1 border-b border-line bg-chrome pr-2 pl-3">
      <ModelLink
        to="/"
        current={false}
        aria-label={named ? `${label} (Wrapt)` : 'Wrapt'}
        className="mr-1 flex h-11 flex-none items-center gap-1.5 rounded-md text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent"
      >
        <Logo size={28} />
        {named && <b className="text-[11px] leading-none font-semibold text-fg-2">{label}</b>}
      </ModelLink>
      <ProjectSwitcher />
      <span aria-hidden="true" className="flex-1" />
      <button
        type="button"
        aria-label="Search"
        aria-keyshortcuts={platform === 'mac' ? 'Meta+K' : 'Control+K'}
        onFocus={preloadPalette}
        onClick={(event) => {
          openPalette(event.currentTarget);
        }}
        className="flex size-11 flex-none items-center justify-center rounded-md text-fg-2 hover:bg-hover hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent"
      >
        <Icon icon={Search} size={19} />
      </button>
      <AccountMenu />
    </header>
  );
}
