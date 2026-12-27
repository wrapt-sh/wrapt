import { useMemo } from 'react';
import { useHiddenModules } from '../projects/current';
import { useShellServices } from '../services';
import { buildNav, type NavModel } from './model';

/**
 * The navigation model for the current user (role and feature gates applied) and the current
 * project (its disabled modules are absent), without the modules of plugins that are not enabled.
 */
export function useNavModel(): NavModel {
  const { registry, nav, user, features } = useShellServices();
  const disabled = useHiddenModules();
  return useMemo(
    () => buildNav(registry, nav, { role: user.role, features }, disabled),
    [registry, nav, user.role, features, disabled],
  );
}
