import { createFileRoute } from '@tanstack/react-router';
import { adminIndexRouteOptions } from '@/shell/routes/admin';

export const Route = createFileRoute('/admin/')({ ...adminIndexRouteOptions });
