import { Button } from '@wrapt/ui';
import { getRouteApi, useRouter, type ErrorComponentProps } from '@tanstack/react-router';
import { z } from 'zod';
import type { PlatformApi } from '@/data/api';
import { isContactRef } from '@/shell/directory/contact-home';
import { followRef } from '@/shell/refs/follow';
import { resolveRefRoute } from '@/shell/refs/resolve-route';
import type { FirstPartyPlugin } from '@/shell/plugins/first-party';
import { missingPluginOfRef } from '@/shell/plugins/missing';
import { pluginAvailabilityQuery } from '@/shell/plugins/queries';
import { availabilityClient, pluginStateIn } from '@/shell/plugins/use-plugin-enabled';
import { MissingPlugin } from '@/shell/plugin-host/MissingPlugin';
import { RefStateView } from '@/shell/refs/RefStateView';
import type { ResolvedRef } from '@/shell/refs/types';
import { NoAccess } from '@/shell/projects/states';
import { getProjectsState, setRedirectSlug } from '@/shell/projects/store';
import { throwReplaceRedirect } from './control-flow';
import type { RouterContext } from './root';

/** `t` is seconds into a recording; a bad value is dropped. */
export const refSearchSchema = z.object({
  t: z.number().int().min(0).optional().catch(undefined),
});

export interface RefBeforeLoadArgs {
  context: RouterContext;
  params: { _splat?: string };
  search: { t?: number | undefined };
  /** `search` is the whole parsed query, before `refSearchSchema` keeps only `t`. */
  location: { hash: string; search?: Record<string, unknown> };
}

export interface RefLoaderArgs {
  context: RouterContext;
  params: { _splat?: string };
  deps: { t: number | undefined };
  location: { hash: string; search?: Record<string, unknown> };
  abortController: AbortController;
  /** True while the router only preloads: a preload never changes the current project. */
  preload?: boolean;
}

/** The OAuth callback's outcome params (ADR-0015, amendment of 2026-12-17). */
const OAUTH_RETURN_PARAMS = ['oauth', 'reason', 'provider', 'connection', 'email'] as const;

/**
 * The redirect's search with the OAuth outcome of `from` added: a sign-in started from a review card
 * can come back to its `/r/` link, and the screen the link leads to says what happened.
 */
export function withOAuthReturn(
  search: Record<string, unknown> | undefined,
  from: Record<string, unknown> | undefined,
): Record<string, unknown> | undefined {
  const kept = OAUTH_RETURN_PARAMS.filter((name) => from?.[name] !== undefined);
  if (kept.length === 0) return search;
  return { ...search, ...Object.fromEntries(kept.map((name) => [name, from?.[name]])) };
}

const viewerOf = ({ shell }: RouterContext) => ({
  role: shell.user.role,
  features: shell.features,
});

const api = getRouteApi('/r/$');

/**
 * What the loader hands the page: the resolved ref, the project no-access state (no title), or the
 * plugin of the ref when this page does not have it.
 */
export type RefPageData =
  ResolvedRef | { noAccessProject: string } | { missingPlugin: FirstPartyPlugin };

function RefPage() {
  const data = api.useLoaderData();
  if ('noAccessProject' in data) return <NoAccess projectName={data.noAccessProject} />;
  if ('missingPlugin' in data) return <MissingPlugin plugin={data.missingPlugin} />;
  return <RefStateView resolved={data} />;
}

/** A resolver failure (network, 5xx): the route error view with Retry. */
function RefResolveError({ error, reset }: ErrorComponentProps) {
  const router = useRouter();
  return (
    <div role="alert" className="flex flex-col items-start gap-3 p-6">
      <h2 className="text-xl font-semibold">Could not look this up</h2>
      <p className="text-md text-fg-2">{error instanceof Error ? error.message : String(error)}</p>
      <Button
        onClick={() => {
          reset();
          void router.invalidate();
        }}
      >
        Retry
      </Button>
    </div>
  );
}

/** Whether the server has the plugin and it is on: then the server knows its items. */
const isOnServer = (plugin: string, shellApi: PlatformApi): Promise<boolean> =>
  availabilityClient()
    .query({ ...pluginAvailabilityQuery(shellApi), staleTime: 'static' })
    .then(
      (answer) => pluginStateIn(answer, plugin) === 'enabled',
      () => false,
    );

/**
 * `/r/$`: the resolver (ADR-0026, C17). The ref is the whole remainder of the path, because a
 * child ref contains a slash (`L-3/run-42`, SHL-FR-110). A known prefix redirects in `beforeLoad`
 * (no network); everything else, and every person and organization, goes through the resolver in
 * the `loader`.
 */
export const refRouteOptions = {
  validateSearch: refSearchSchema,
  staticData: { title: 'Reference', icon: 'link' },
  beforeLoad: ({ context, params, search, location }: RefBeforeLoadArgs) => {
    const splat = params._splat ?? '';
    const routed = resolveRefRoute(
      { splat, t: search.t, hash: location.hash },
      context.shell.registry,
      viewerOf(context),
    );
    // With projects on, the server decides where a ref lives (its project), so the loader asks.
    // It also decides whether the CRM or the panel opens a contact.
    const contact = !__WRAPT_CORE__ && isContactRef(splat);
    if (routed.kind === 'redirect' && !getProjectsState().enabled && !contact)
      throwReplaceRedirect({ ...routed, search: withOAuthReturn(routed.search, location.search) });
  },
  // `t` travels to the followed route, so a change of `?t=` alone must run the loader again.
  loaderDeps: ({ search }: { search: { t?: number | undefined } }) => ({ t: search.t }),
  loader: async ({
    context,
    params,
    deps,
    location,
    abortController,
    preload = false,
  }: RefLoaderArgs): Promise<RefPageData> => {
    const { t } = deps;
    const missingPlugin = missingPluginOfRef(params._splat ?? '', context.shell.registry);
    if (missingPlugin && !(await isOnServer(missingPlugin.id, context.shell.api)))
      return { missingPlugin };
    const projects = getProjectsState();
    const outcome = await followRef({
      input: { splat: params._splat ?? '', t, hash: location.hash },
      shell: context.shell,
      origin: window.location.origin,
      signal: abortController.signal,
      projects: { enabled: projects.enabled, slugs: projects.projects.map((p) => p.slug) },
      ...(projects.committedSlug === null ? {} : { currentProject: projects.committedSlug }),
    });
    if (outcome.kind === 'no_access') return { noAccessProject: outcome.projectName };
    if (outcome.kind === 'redirect') {
      // The ref's project is the redirect's destination, so the public URL carries its slug (the
      // project guard does the same for an old link); it is committed when the navigation is.
      if (outcome.project && !preload) setRedirectSlug(outcome.project);
      throwReplaceRedirect({
        to: outcome.to,
        params: outcome.params,
        search: withOAuthReturn(outcome.search, location.search),
        hash: outcome.hash,
      });
    }
    return outcome.resolved;
  },
  component: RefPage,
  errorComponent: RefResolveError,
};
