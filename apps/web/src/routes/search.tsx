import { createFileRoute } from '@tanstack/react-router';
import { searchRouteOptions } from '@/shell/routes/search';

export const Route = createFileRoute('/search')({ ...searchRouteOptions });
