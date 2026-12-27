import { createContext } from 'react';
import type { ShellServices } from './services';

/**
 * The React context that carries the shell services. It lives in this leaf file, with a
 * type-only import, so components that sit under module manifests (`EntityLink`,
 * `HoverCardHost`) can read it without importing `services.ts`, which imports the module
 * registry and would close an import cycle. `services.ts` re-exports it.
 */
export const ShellServicesContext = createContext<ShellServices | null>(null);
