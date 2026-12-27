import { index, rootRoute } from '@tanstack/virtual-file-routes';
import { moduleMounts } from './module-mounts.gen';

export default rootRoute('__root.tsx', [index('index.tsx'), ...moduleMounts]);
