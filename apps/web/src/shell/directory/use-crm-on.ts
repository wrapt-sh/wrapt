import { use } from 'react';
import { usePluginEnabled } from '../plugins/use-plugin-enabled';
import { projectOf, useProjectsState } from '../projects/selectors';
import { ShellServicesContext } from '../services-context';
import { crmVisible } from './contact-home';

// A leaf, like `use-plugin-enabled.ts`: the SDK and `EntityLink` reach it, so it must not import
// `services.ts` (an import cycle through the module registry).

/**
 * Whether the CRM is there for the viewer in this project: the plugin is on, the project has not
 * switched it off, and no setting hides it. Without shell services (a story, a bare test) it is on.
 * `ask: false`, for what is no contact, reads as on and starts no request.
 */
export function useCrmOn(ask = true): boolean {
  const services = use(ShellServicesContext);
  const enabled = usePluginEnabled(ask ? 'crm' : '');
  const projects = useProjectsState();
  if (!ask) return true;
  if (!enabled) return false;
  if (projects.enabled) {
    const crm = projectOf(projects)?.modules.find((m) => m.id === 'crm');
    if (crm?.enabled === false) return false;
  }
  if (services === null) return true;
  return crmVisible(services.registry, { role: services.user.role, features: services.features });
}
