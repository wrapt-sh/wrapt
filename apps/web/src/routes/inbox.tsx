import { createFileRoute } from '@tanstack/react-router';
import { inboxRouteOptions } from '@/shell/routes/inbox';

export const Route = createFileRoute('/inbox')({ ...inboxRouteOptions });
