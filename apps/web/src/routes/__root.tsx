import { createRootRouteWithContext } from '@tanstack/react-router';
import { rootRouteOptions, type RouterContext } from '@/shell/routes/root';

export const Route = createRootRouteWithContext<RouterContext>()({ ...rootRouteOptions });
