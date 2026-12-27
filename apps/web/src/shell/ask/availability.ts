import { useCurrentProject } from '@/shell/projects/selectors';
import type { LaunchAvailability } from '@/shell/sdk/manifest';
import { useShellServices } from '@/shell/services';

/**
 * Whether Ask is offered (plan E15, SHL-FR-148): `Bootstrap.ask` says so (members and admins in a
 * browser session, with a provider key and the route on), and there is a project to ask in.
 * `Bootstrap.ask` is optional in the schema (HL2): absent reads as off. Home's Ask mode, the ⌘J
 * binding, the overlay, the palette's Ask row and Home's ⌘J hint all read it (HL6, HL7). A leaf
 * module: the app frame imports it without the Ask screens.
 */
export function useAskAvailability(): LaunchAvailability {
  const { bootstrap } = useShellServices();
  const project = useCurrentProject();
  const ask = bootstrap.ask;
  if (!ask?.available)
    return { available: false, reason: ask?.reason ?? 'This server does not offer Ask.' };
  if (!project) return { available: false, reason: 'There is no project to ask in.' };
  return { available: true };
}
