import { Outlet, useRouterState } from '@tanstack/react-router';
import { AskOverlayHost } from '@/shell/ask/AskOverlayHost';
import { OAuthFailureNotice } from '@/shell/integrations/OAuthFailureNotice';
import { isWelcomePath } from '@/shell/onboarding/state';
import { isSetupPath } from '@/shell/setup/state';
import { PaletteHost } from '@/shell/palette/PaletteHost';
import { ProjectGate } from '@/shell/projects/ProjectGate';
import { PeekHost } from '@/shell/peek/PeekHost';
import { ShortcutProvider } from '@/shell/keyboard/ShortcutProvider';
import { ShortcutHost } from '@/shell/keyboard/ShortcutHost';
import { SystemBanners } from '@/shell/system/SystemBanners';
import { VisitTracker } from '@/shell/visits';
import { LazyToaster } from './LazyToaster';
import { RouteAnnouncer } from './RouteAnnouncer';
import { SkipLink } from './SkipLink';
import { ModuleRail } from './ModuleRail';
import { FrameViewBar } from './ViewBar';
import { InboxCountsProvider } from './use-inbox-counts';
import { PhoneBottom } from './PhoneChrome';
import { PhoneTopBar } from './PhoneTopBar';
import { usePhoneLayout } from './use-phone-layout';
import { ViewBarProvider } from './ViewBarSlot';

/**
 * The first-run checklist's frame (mockup `body.ob-full`): no module rail, view bar, palette, peek
 * or shortcuts, because none of their calls is allowed while onboarding is pending. The skip link,
 * the route announcer and the toaster stay. The shortcut runtime is there with no bindings (no
 * `ShortcutHost`), so a shared overlay can push its scope; no shortcut runs here.
 */
function WelcomeFrame() {
  return (
    <ShortcutProvider>
      <SkipLink />
      <main
        id="main"
        tabIndex={-1}
        className="flex min-h-screen flex-col items-center bg-bg px-4 pb-14 outline-none"
      >
        <Outlet />
      </main>
      <RouteAnnouncer />
      <LazyToaster />
    </ShortcutProvider>
  );
}

/** Setup is a page of its own (ADR-0130): its screens bring their landmark and background. */
function SetupFrame() {
  return (
    <ShortcutProvider>
      <Outlet />
      <RouteAnnouncer />
      <LazyToaster />
    </ShortcutProvider>
  );
}

export function AppFrame() {
  const alone = useRouterState({
    select: (s) =>
      isWelcomePath(s.location.pathname)
        ? 'welcome'
        : isSetupPath(s.location.pathname)
          ? 'setup'
          : null,
  });
  const phone = usePhoneLayout();
  if (alone === 'welcome') return <WelcomeFrame />;
  if (alone === 'setup') return <SetupFrame />;
  return (
    <ShortcutProvider>
      <InboxCountsProvider>
        <SkipLink />
        {/* One stable tree: only the chrome around the page changes with the viewport, so the
            routed page (and its local state, such as a composer draft) survives rotating a phone.
            Phone (OS3e): a top bar and a bottom tab bar; the view is full-bleed, no inset panel.
            Desktop: the rail on the left, the view on an inset rounded panel (UR1); `overflow-clip`,
            not `hidden`, keeps `position: sticky` working inside modules. */}
        <div
          className={
            phone ? 'flex h-dvh min-h-0 flex-col bg-chrome' : 'flex min-h-screen bg-chrome'
          }
        >
          {phone ? <PhoneTopBar /> : <ModuleRail />}
          <div className={phone ? 'flex min-h-0 flex-1 flex-col' : 'flex min-w-0 flex-1 flex-col'}>
            <SystemBanners />
            <ViewBarProvider>
              <main
                id="main"
                tabIndex={-1}
                className={
                  phone
                    ? 'min-h-0 min-w-0 flex-1 overflow-y-auto overscroll-contain bg-bg outline-none [-webkit-overflow-scrolling:touch]'
                    : 'm-2 ml-0 min-w-0 flex-1 overflow-clip rounded-lg border border-line bg-bg'
                }
              >
                <FrameViewBar />
                <ProjectGate>
                  <Outlet />
                </ProjectGate>
              </main>
            </ViewBarProvider>
          </div>
          {phone && <PhoneBottom />}
        </div>
        <RouteAnnouncer />
        <VisitTracker />
        <OAuthFailureNotice />
        <PeekHost />
        <PaletteHost />
        <AskOverlayHost />
        <ShortcutHost />
        <LazyToaster />
      </InboxCountsProvider>
    </ShortcutProvider>
  );
}
