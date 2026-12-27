import { getRouteApi } from '@tanstack/react-router';
import { lazy, Suspense } from 'react';
import { useShellServices } from '@/shell/services';
import { LoadingState, NotFoundState } from '@/shell/states/States';
import { AccountSection } from './account/AccountSection';
import { MyConnectionsSection } from './MyConnectionsSection';
import { PlaceholderSection } from './PlaceholderSection';
import { ProfileSection } from './ProfileSection';
import { PasskeysSection } from '@/shell/account/passkeys/PasskeysSection';
import { SessionsSection } from './SessionsSection';
import { TokensSection } from './TokensSection';
import { NotificationsSection } from './NotificationsSection';

// Administrators only and rarely opened: its own chunk (ADR-0020).
const MoveSection = lazy(() =>
  import('./move/MoveSection').then((m) => ({ default: m.MoveSection })),
);

const sectionApi = getRouteApi('/settings/$section');

/** `/settings/$section`: a shell section, a module's section, or the not-found state. */
export function SettingsSection() {
  const { section } = sectionApi.useParams();
  const { registry, user, features } = useShellServices();
  switch (section) {
    case 'profile':
      return <ProfileSection />;
    case 'account':
      return <AccountSection />;
    case 'appearance':
      return (
        <PlaceholderSection title="Appearance">
          The theme (System, Light or Dark) is set from the account menu for now.
        </PlaceholderSection>
      );
    case 'shortcuts':
      return (
        <PlaceholderSection title="Shortcuts">
          Press ? anywhere to see the keyboard shortcuts.
        </PlaceholderSection>
      );
    case 'notifications':
      return <NotificationsSection />;
    case 'tokens':
      return <TokensSection />;
    case 'sessions':
      return <SessionsSection />;
    case 'passkeys':
      return <PasskeysSection />;
    case 'connections':
      return <MyConnectionsSection />;
    case 'move':
      return (
        <Suspense fallback={<LoadingState />}>
          <MoveSection />
        </Suspense>
      );
    default: {
      const entry = registry
        .sectionsFor('settings', { role: user.role, features })
        .find((e) => e.path === `/settings/${section}`);
      if (!entry) return <NotFoundState title="Section not found" />;
      const { Section } = entry.section;
      return (
        <Suspense fallback={<LoadingState />}>
          <Section key={section} />
        </Suspense>
      );
    }
  }
}
