import { modules as appModules } from '@/modules';
import { widgetModule } from '@/test/fixtures/widgets/module';
import type { ModuleManifest } from '@/shell/sdk/manifest';

/**
 * The app's modules plus the widget fixture module, for the data layer's registry. The fixture
 * borrows a real module id (ModuleId is a closed union), so it replaces the app module with that
 * id: module ids are unique in a registry.
 */
export function appModulesWith(): readonly ModuleManifest[] {
  return [...appModules.filter((m) => m.id !== widgetModule.id), widgetModule];
}
