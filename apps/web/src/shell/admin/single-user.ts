import { useQuery } from '@tanstack/react-query';
import { useShellServices } from '@/shell/services';
import { setupInstanceQuery } from '@/shell/setup/queries';

/**
 * Whether this Wrapt is in single-user mode (admin-menu-groups plan D4, D6), from the admin's
 * instance view: `'pending'` while it loads, `true` when the server says so, and `false` otherwise,
 * also when the read fails (the server stays the authority, so a failed read hides nothing).
 * Admins only: anyone else gets `false` and sends no request.
 */
export function useSingleUser(): boolean | 'pending' {
  const { api, user } = useShellServices();
  const admin = user.role === 'admin';
  const instance = useQuery({ ...setupInstanceQuery(api), enabled: admin });
  if (!admin || instance.isError) return false;
  if (instance.isPending) return 'pending';
  return instance.data.single_user;
}
