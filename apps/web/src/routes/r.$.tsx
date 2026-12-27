import { createFileRoute } from '@tanstack/react-router';
import { refRouteOptions } from '@/shell/routes/r';

export const Route = createFileRoute('/r/$')({ ...refRouteOptions });
