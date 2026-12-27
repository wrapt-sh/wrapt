import type { PlatformApi } from '@/data/api';
import type { LocationAdapter } from '@/boot/location';
import { MovedPage } from '@/shell/move/MovedPage';
import { ReceivingPage } from '@/shell/move/ReceivingPage';
import { useMoveRefusal } from '@/shell/move/refusal';
import { SetupEntryPage } from '@/shell/setup/entry/SetupEntryPage';
import { LocalSetupPage } from '@/shell/setup/local/LocalSetupPage';
import { isSetupPath } from '@/shell/setup/state';
import { AuthPage } from './AuthCard';
import { InvitePage } from './InvitePage';
import { LoginPage } from './LoginPage';
import { MagicLinkConfirmPage } from './MagicLinkConfirmPage';
import { LOCAL_SETUP_PATH } from './public-paths';
import { RefusedPage } from './RefusedPage';
import { ResetPage } from './ResetPage';
import { SignupConfirmPage } from './SignupConfirmPage';
import { SignupPage } from './SignupPage';

export { isPublicPath } from './public-paths';

export interface PublicAppProps {
  api: PlatformApi;
  location: LocationAdapter;
  /** Tests: replaces `history.replaceState`. */
  replaceUrl?: (url: string) => void;
}

/** The pages a person sees before they have a session. */
export function PublicApp({ api, location, replaceUrl }: PublicAppProps) {
  const redirect = replaceUrl ? { replaceUrl } : {};
  // A moved or receiving Wrapt answers `GET /auth/options` (and every other call) with 410 or 503.
  const refusal = useMoveRefusal();
  if (refusal?.kind === 'moved')
    return (
      <MovedPage
        movedTo={refusal.movedTo}
        fallbackDeleteAt={refusal.fallbackDeleteAt}
        commitAcked={refusal.commitAcked}
      />
    );
  if (refusal?.kind === 'receiving') return <ReceivingPage location={location} />;
  // The desktop app's hidden page: no card, and nothing for people to see (OV3b D2).
  if (location.pathname === LOCAL_SETUP_PATH) return <LocalSetupPage api={api} />;
  // Setup is a page of its own, not a card (ADR-0130).
  if (isSetupPath(location.pathname)) {
    return <SetupEntryPage api={api} location={location} {...redirect} />;
  }
  return (
    <AuthPage>
      {(() => {
        switch (location.pathname) {
          case '/login':
            return <LoginPage api={api} location={location} />;
          case '/login/refused':
            return <RefusedPage api={api} location={location} />;
          case '/login/magic':
            return <MagicLinkConfirmPage api={api} location={location} {...redirect} />;
          case '/signup':
            return <SignupPage api={api} location={location} />;
          case '/signup/confirm':
            return <SignupConfirmPage api={api} location={location} {...redirect} />;
          case '/reset':
            return <ResetPage api={api} location={location} {...redirect} />;
          default:
            return <InvitePage api={api} location={location} {...redirect} />;
        }
      })()}
    </AuthPage>
  );
}
