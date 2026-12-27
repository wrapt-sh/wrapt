import { createFileRoute } from '@tanstack/react-router';
import { pluginPanelRouteOptions } from '@/shell/routes/plugin-panel';

export const Route = createFileRoute('/plugins/$id/panels/$panel')({ ...pluginPanelRouteOptions });
