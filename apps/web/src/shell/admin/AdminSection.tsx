import { getRouteApi, Navigate } from '@tanstack/react-router';
import { lazy, Suspense } from 'react';
import { useShellServices } from '@/shell/services';
import { LoadingState, NotFoundState } from '@/shell/states/States';
import { SINGLE_USER_HIDDEN } from './sections';
import { useSingleUser } from './single-user';
import { ConnectionsList } from '@/shell/integrations/ConnectionsList';
import { UsersSection } from './UsersSection';
import { GrantsSection } from './grants/GrantsSection';
import { useProjects } from '@/shell/projects/current';
import { AuditSection } from './audit/AuditSection';
import { SystemSection } from './system/SystemSection';
import { InstanceSection } from './instance/InstanceSection';
import { OnboardingSection } from './onboarding/OnboardingSection';
import { PluginsSection } from './plugins/PluginsSection';
import { SignInSection } from './signin/SignInSection';
import { EmailDeliverySection } from './email-delivery/EmailDeliverySection';

const sectionApi = getRouteApi('/admin/$section');

const ProjectsSection = lazy(() =>
  import('@/shell/projects/admin/ProjectsSection').then((m) => ({ default: m.ProjectsSection })),
);

/** `/admin/$section`: a shell section, a module's section, or the not-found state. */
export function AdminSection() {
  const { section } = sectionApi.useParams();
  const { registry, user, features } = useShellServices();
  const { projects } = useProjects();
  const singleUser = useSingleUser();
  // Admin → Projects is also for project admins (PRD-14 FR-50): they list and manage their own.
  if (section === 'projects') {
    if (user.role !== 'admin' && !projects.some((p) => p.role === 'admin')) return null;
    return (
      <Suspense fallback={<LoadingState />}>
        <ProjectsSection />
      </Suspense>
    );
  }
  // The Threads projects section is gone (PRD-14 section 15): a project is the platform's, so an old
  // link or bookmark goes to Admin → Projects, where its repos and skills are managed.
  if (section === 'threads.projects')
    return <Navigate to="/admin/$section" params={{ section: 'projects' }} replace />;
  // `/admin/runners` is where the DigitalOcean sign-in returns the person (cloud runners): Threads'
  // runner section is `threads.runners`, and the return parameters (`oauth`, `provider`,
  // `connection`, `reason`) go along.
  if (section === 'runners')
    return (
      <Navigate
        to="/admin/$section"
        params={{ section: 'threads.runners' }}
        search={(prev) => prev}
        replace
      />
    );
  // The layout shows the no-access state to non-admins; nothing here runs for them.
  if (user.role !== 'admin') return null;
  // A single-user Wrapt has no Users, Sign-in or Grants (admin-menu-groups plan D6): their links go
  // to Projects. Nothing of them loads until the instance view says which kind of Wrapt this is.
  if (SINGLE_USER_HIDDEN.includes(section)) {
    if (singleUser === 'pending') return <LoadingState />;
    if (singleUser)
      return <Navigate to="/admin/$section" params={{ section: 'projects' }} replace />;
  }
  if (section === 'users') return <UsersSection />;
  if (section === 'grants') return <GrantsSection />;
  if (section === 'integrations') return <ConnectionsList scope="org" />;
  if (section === 'audit') return <AuditSection />;
  if (section === 'system') return <SystemSection />;
  if (section === 'plugins') return <PluginsSection />;
  if (section === 'onboarding') return <OnboardingSection />;
  if (section === 'signin') return <SignInSection />;
  if (section === 'instance') return <InstanceSection />;
  if (section === 'email') return <EmailDeliverySection />;
  const entry = registry
    .sectionsFor('admin', { role: user.role, features })
    .find((e) => e.path === `/admin/${section}`);
  if (!entry) return <NotFoundState title="Section not found" />;
  const { Section } = entry.section;
  return (
    <Suspense fallback={<LoadingState />}>
      <Section key={section} />
    </Suspense>
  );
}
