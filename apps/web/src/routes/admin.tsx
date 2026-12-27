import { createFileRoute } from '@tanstack/react-router';
import { adminRouteOptions } from '@/shell/routes/admin';

export const Route = createFileRoute('/admin')({ ...adminRouteOptions });
