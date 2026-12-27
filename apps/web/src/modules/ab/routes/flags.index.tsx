import { createFileRoute } from '@tanstack/react-router';
import { FlagsLayout } from '../components/FlagsLayout';
import { abSearchSchema } from '../search-params';

export const Route = createFileRoute('/ab/flags/')({
  validateSearch: abSearchSchema,
  staticData: { title: 'Flags', icon: 'ab' },
  component: FlagsRoute,
});

/** `/ab/flags` hands over to the first flag once the list has loaded. */
function FlagsRoute() {
  return <FlagsLayout landing />;
}
