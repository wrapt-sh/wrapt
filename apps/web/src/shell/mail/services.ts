import { use } from 'react';
import { ShellServicesContext } from '../services-context';
import type { ShellServices } from '../services';

/**
 * The shell services for the mail pieces. They are exported through the SDK, so they must not
 * import `services.ts` (it imports the module registry and would close an import cycle): this reads
 * the context from its leaf file, as `EntityLink` does.
 */
export function useMailServices(): ShellServices {
  const services = use(ShellServicesContext);
  if (!services) throw new Error('useMailServices needs a ShellServicesContext provider');
  return services;
}
