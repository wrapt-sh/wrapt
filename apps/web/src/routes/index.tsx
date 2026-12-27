import { createFileRoute } from '@tanstack/react-router';
import { homeRouteOptions } from '@/shell/routes/home';

export const Route = createFileRoute('/')({ ...homeRouteOptions });
