import { createFileRoute } from '@tanstack/react-router';
import { adminSectionRouteOptions } from '@/shell/routes/admin';

export const Route = createFileRoute('/admin/$section')({ ...adminSectionRouteOptions });
