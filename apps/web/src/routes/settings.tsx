import { createFileRoute } from '@tanstack/react-router';
import { settingsRouteOptions } from '@/shell/routes/settings';

export const Route = createFileRoute('/settings')({ ...settingsRouteOptions });
