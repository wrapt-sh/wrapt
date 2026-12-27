import { createFileRoute } from '@tanstack/react-router';
import { settingsSectionRouteOptions } from '@/shell/routes/settings';

export const Route = createFileRoute('/settings/$section')({ ...settingsSectionRouteOptions });
