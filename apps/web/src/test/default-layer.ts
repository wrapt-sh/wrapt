import { QueryClient } from '@tanstack/react-query';
import { getDataLayer, setDataLayer } from '@/data/current';
import { createDataLayer, type DataLayer } from '@/data/layer';
import { createModuleRegistry } from '@/shell/registry';

/**
 * A bare data layer for isolated presentation tests and stories (a row's context menu patches
 * through the SDK, which reads the layer). Installed only when the test brought none of its own.
 * Modules cannot import the data layer (ADR-0020 Boundaries), so the host installs it here.
 */
export function installDefaultDataLayer(): DataLayer | undefined {
  try {
    getDataLayer();
    return undefined;
  } catch {
    const layer = createDataLayer(new QueryClient(), {
      registry: createModuleRegistry([]),
      viewer: () => ({ role: 'member', features: [] }),
    });
    setDataLayer(layer);
    return layer;
  }
}

export function removeDefaultDataLayer(layer: DataLayer | undefined): void {
  if (!layer) return;
  try {
    if (getDataLayer() === layer) setDataLayer(undefined);
  } catch {
    // The test already removed it.
  }
  layer.dispose();
}
