import type { ModuleManifest } from '@/shell/sdk';
import tasks from './tasks/manifest';
import notes from './notes/manifest';

export const modules = [tasks, notes] as const satisfies readonly ModuleManifest[];
