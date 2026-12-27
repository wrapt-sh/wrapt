import { createFileRoute } from '@tanstack/react-router';
import { settingsIndexRouteOptions } from '@/shell/routes/settings';

export const Route = createFileRoute('/settings/')({ ...settingsIndexRouteOptions });
