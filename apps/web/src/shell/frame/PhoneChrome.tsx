import { useRouterState } from '@tanstack/react-router';
import { Suspense, useRef, useState } from 'react';
import { useNavModel } from '@/shell/nav/use-nav';
import { InstallHint, useInstallHint } from './InstallHint';
import { createRetryableLazy, LazyBoundary } from './LazyBoundary';
import { phoneTabs } from './phone-model';
import { TabBar } from './TabBar';
import { useInboxCounts } from './use-inbox-counts';

// The sheet is opened on a tap of More, so it stays out of the entry chunk.
const loadSheet = () => import('./MoreSheet');
const MoreSheet = createRetryableLazy(loadSheet);

/**
 * The phone frame's bottom half (OS3e, ADR-0116 section 3; mockup `.tabbar` under 768 px): a spacer
 * that leaves room for the fixed tab bar (and the hint above it) under the scrolling view, the
 * install hint, the bottom tab bar and the lazy More sheet. It is a sibling of the page, not its
 * parent, so the routed page stays mounted when the viewport crosses 768 px.
 */
export function PhoneBottom() {
  const nav = useNavModel();
  const pathname = useRouterState({ select: (s) => s.location.pathname });
  const counts = useInboxCounts();
  const hint = useInstallHint();
  const [moreOpen, setMoreOpen] = useState(false);
  const moreTab = useRef<HTMLButtonElement>(null);
  const inbox = pathname === '/inbox' || pathname.startsWith('/inbox/');
  const active = inbox ? 'inbox' : nav.activeTop(pathname)?.id;
  const model = phoneTabs(nav.top, active);
  const close = (restore: boolean) => {
    setMoreOpen(false);
    if (restore) moreTab.current?.focus();
  };
  return (
    <>
      <div
        aria-hidden="true"
        className={
          hint.visible
            ? 'h-[calc(56px+52px+env(safe-area-inset-bottom,0px))] flex-none'
            : 'h-[calc(56px+env(safe-area-inset-bottom,0px))] flex-none'
        }
      />
      <InstallHint state={hint} />
      <TabBar
        tabs={model.tabs}
        moreCurrent={model.moreCurrent}
        moreOpen={moreOpen}
        unread={counts?.unread ?? 0}
        moreRef={moreTab}
        onMore={() => {
          setMoreOpen((open) => !open);
        }}
      />
      {moreOpen && (
        <LazyBoundary onReload={MoreSheet.reset} floating>
          <Suspense fallback={null}>
            <MoreSheet entries={model.more} install={hint} invoker={moreTab} onClose={close} />
          </Suspense>
        </LazyBoundary>
      )}
    </>
  );
}
