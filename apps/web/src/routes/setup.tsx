import { createFileRoute } from '@tanstack/react-router';
import { setupRouteOptions } from '@/shell/routes/setup';

export const Route = createFileRoute('/setup')({ ...setupRouteOptions });
