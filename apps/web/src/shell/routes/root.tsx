import type { QueryClient } from '@tanstack/react-query';
import { useRouteContext } from '@tanstack/react-router';
import { z } from 'zod';
import { AppFrame } from '@/shell/frame/AppFrame';
import { NotFound } from '@/shell/frame/NotFound';
import { RootError } from '@/shell/frame/RootError';
import { isWelcomePath, WELCOME_PATH } from '@/shell/onboarding/state';
import { isSetupPath, SETUP_PATH } from '@/shell/setup/state';
import { ShellServicesContext, type ShellServices } from '@/shell/services';
import { projectGuard, type ProjectGuardLocation } from '@/shell/projects/guard';
import { throwReplaceRedirect } from './control-flow';
import { refParam, setupParam } from './search-params';

/** The root route's context: everything loaders, `beforeLoad` and components need (plan 4.4). */
export interface RouterContext {
  queryClient: QueryClient;
  shell: ShellServices;
}

/**
 * Global search params, accepted on every route: `peek=<ref>` opens the peek drawer, `setup=1` a
 * module's setup.
 */
export const rootSearchSchema = z.object({ peek: refParam, setup: setupParam.optional() });

function RootLayout() {
  const { shell } = useRouteContext({ from: '__root__' });
  return (
    <ShellServicesContext value={shell}>
      <AppFrame />
    </ShellServicesContext>
  );
}

/**
 * The onboarding guard (ADR-0109): a pending person is sent to `/welcome` from everywhere, with
 * the search (`oauth`, `reason`, `provider`) along; anybody else is sent away from it. Guests and
 * the states `not_required` and `done` are never pending. The server is the boundary; this keeps
 * the SPA from showing screens whose calls would be refused.
 */
export function onboardingGuard({
  context,
  location,
}: {
  context: RouterContext;
  location: { pathname: string; search: Record<string, unknown> };
}): void {
  const pending = context.shell.onboarding?.isPending() ?? false;
  const onWelcome = isWelcomePath(location.pathname);
  if (pending && !onWelcome) throwReplaceRedirect({ to: WELCOME_PATH, search: location.search });
  if (!pending && onWelcome) throwReplaceRedirect({ to: '/' });
}

/**
 * The setup guard (ADR-0120): an admin whose instance setup is pending (`bootstrap.setup_pending`)
 * is sent to `/setup` from every other route. Nobody else is held, and a person held on the
 * onboarding checklist stays there (the onboarding guard ran first). `/setup` itself shows Not
 * found to anyone who should not see setup.
 */
export function setupGuard({
  context,
  location,
}: {
  context: RouterContext;
  location: { pathname: string };
}): void {
  if (context.shell.user.role !== 'admin') return;
  if (context.shell.onboarding?.isPending() ?? false) return;
  const pending = context.shell.setup?.isPending() ?? false;
  if (pending && !isSetupPath(location.pathname)) throwReplaceRedirect({ to: SETUP_PATH });
}

/**
 * The root `beforeLoad`: the onboarding guard first, then the setup guard, then the project guard
 * (plan D2), which does nothing unless `bootstrap.isolation` is on.
 */
export async function rootBeforeLoad({
  context,
  location,
  preload,
  abortController,
}: {
  context: RouterContext;
  location: ProjectGuardLocation;
  preload?: boolean;
  abortController?: AbortController;
}): Promise<void> {
  onboardingGuard({ context, location });
  setupGuard({ context, location });
  await projectGuard({
    context,
    location,
    ...(preload === undefined ? {} : { preload }),
    ...(abortController === undefined ? {} : { abortController }),
  });
}

/** Shared by the file route (`src/routes/__root.tsx`) and the test route tree (`src/test/route-tree.tsx`). */
export const rootRouteOptions = {
  beforeLoad: rootBeforeLoad,
  component: RootLayout,
  errorComponent: RootError,
  notFoundComponent: NotFound,
  validateSearch: rootSearchSchema,
};
