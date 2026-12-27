import { createFileRoute } from '@tanstack/react-router';
import { inboxTabRouteOptions } from '@/shell/routes/inbox';

export const Route = createFileRoute('/inbox/$tab')({ ...inboxTabRouteOptions });
