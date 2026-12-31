import { index, rootRoute, type VirtualRouteNode } from '@tanstack/virtual-file-routes';
import { moduleMounts } from './module-mounts.gen';

export const routeConfig = (mounts: VirtualRouteNode[]) =>
  rootRoute('__root.tsx', [index('index.tsx'), ...mounts]);

export default routeConfig(moduleMounts);
