import { use } from 'react';
import { projectOf, useProjectsState } from '../projects/selectors';
import { ShellServicesContext } from '../services-context';
import { mayComplete } from './pending';

// A leaf file on purpose, like `use-plugin-enabled.ts`: `shell/sdk` re-exports it, so it must
// never reach `services.ts` or `modules/index.ts` (an import cycle).

/**
 * Whether nobody has set the module up here and the person cannot do it: its empty screen then
 * says that an administrator can. The module decides what empty means.
 */
export function useAwaitsAdminSetup(module: string): boolean {
  const services = use(ShellServicesContext);
  const project = projectOf(useProjectsState());
  const spec = services?.registry.modules.find((m) => m.id === module)?.setup;
  const entry = project?.modules.find((m) => m.id === module);
  return (
    services !== null &&
    spec !== undefined &&
    project !== undefined &&
    entry?.enabled === true &&
    entry.setup === undefined &&
    !mayComplete(spec, services.user.role, project.role)
  );
}
