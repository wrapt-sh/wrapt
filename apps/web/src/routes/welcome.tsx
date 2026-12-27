import { createFileRoute } from '@tanstack/react-router';
import { welcomeRouteOptions } from '@/shell/routes/welcome';

export const Route = createFileRoute('/welcome')({ ...welcomeRouteOptions });
