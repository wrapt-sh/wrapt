import { createFileRoute } from '@tanstack/react-router';
import { SessionsScreen } from '../components/SessionsScreen';
import { threadSearchSchema } from '../search-params';

export const Route = createFileRoute('/threads/')({
  validateSearch: threadSearchSchema,
  component: SessionsScreen,
});
