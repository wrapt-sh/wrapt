import { modules } from '@/modules';
import { createModuleRegistry } from './registry';

/** The app's registry, built once from `src/modules/index.ts`. A bad manifest fails at boot. */
export const registry = createModuleRegistry(modules);
