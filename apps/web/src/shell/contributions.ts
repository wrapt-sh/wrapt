import { useRouter } from '@tanstack/react-router';
import { usePluginCheck } from './plugins/use-plugin-enabled';
import { contributionsTo, type Contribution, type ExtensionPoint } from './sdk/extension-points';

/**
 * What the visible modules add to a point (`ModuleManifest.contributes`), in module order. A plugin
 * that is switched off while the page is open leaves at once.
 */
export function useContributions<T>(point: ExtensionPoint<T>): readonly Contribution<T>[] {
  const { registry, features, user } = useRouter().options.context.shell;
  const isOn = usePluginCheck();
  const modules = registry
    .visibleModules({ role: user.role, features })
    .filter((module) => isOn(module.plugin ?? module.id));
  return contributionsTo(modules, point);
}
