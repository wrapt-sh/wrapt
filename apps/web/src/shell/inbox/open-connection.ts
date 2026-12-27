import { useQueryClient } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { useShellServices } from '@/shell/services';
import { connectionsQuery } from '@/shell/integrations/queries';

/**
 * Where a `harness.connection_reauth` item goes (plan D8): Admin → Integrations for an
 * organization connection, Settings → My connections for a personal one, looked up by id in the
 * cached or fetched connections. When the lookup fails the viewer's role decides.
 */
export function useOpenConnection(): (id: string | null) => Promise<void> {
  const { api, user } = useShellServices();
  const queryClient = useQueryClient();
  const router = useRouter();
  return async (id) => {
    const fallback = user.role === 'admin' ? '/admin/integrations' : '/settings/connections';
    let to = fallback;
    if (id) {
      try {
        const all = await queryClient.query({ ...connectionsQuery(api), staleTime: 30_000 });
        const found = all.find((c) => c.id === id);
        if (found)
          to = found.scope_kind === 'org' ? '/admin/integrations' : '/settings/connections';
      } catch {
        // The role fallback stands.
      }
    }
    await router.navigate({ href: to } as never);
  };
}
