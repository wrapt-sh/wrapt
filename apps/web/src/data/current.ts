import type { DataLayer } from './layer';

let current: DataLayer | undefined;

/** Boot (and tests) install the app's data layer once; the SDK functions read it. */
export function setDataLayer(layer: DataLayer | undefined): void {
  current = layer;
}

export function getDataLayer(): DataLayer {
  if (!current) {
    throw new Error(
      'The data layer is not installed: call setDataLayer(createDataLayer(...)) at boot.',
    );
  }
  return current;
}
