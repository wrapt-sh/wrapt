import { useRouter } from '@tanstack/react-router';
import { isModuleVisible } from './gating';
import type { ModuleId } from './sdk/manifest';

/**
 * Whether a module is enabled for the signed-in user in this app: it is in the registry (the
 * server's `bootstrap.modules`) and its role and feature gates let the viewer in. A module that
 * links to another module's screen asks this first, so it never draws a link that ends in the
 * "not found" state (CRM-FR-30: evidence links).
 */
export function useModuleEnabled(id: ModuleId): boolean {
  // The router context, like `useCurrentUser`: the SDK must not import `services.ts` statically.
  const { registry, features, user } = useRouter().options.context.shell;
  const manifest = registry.get(id);
  return manifest !== undefined && isModuleVisible(manifest, { role: user.role, features });
}
