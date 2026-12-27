import { createFileRoute } from '@tanstack/react-router';

export const Route = createFileRoute('/tasks/')({
  validateSearch: (search: Record<string, unknown>) => search,
  component: () => null,
});
