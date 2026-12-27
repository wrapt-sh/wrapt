import { createFileRoute } from '@tanstack/react-router';
import { FlagDetail } from '../components/FlagDetail';
import { FlagsLayout } from '../components/FlagsLayout';
import { abSearchSchema } from '../search-params';

export const Route = createFileRoute('/ab/flags/$ref')({
  validateSearch: abSearchSchema,
  staticData: { title: 'Flags', icon: 'ab' },
  component: FlagRoute,
});

/** The split around one flag: the list and, in the pane, the flag. */
function FlagRoute() {
  const { ref } = Route.useParams();
  return (
    <FlagsLayout currentKey={ref}>
      <FlagDetail refKey={ref} />
    </FlagsLayout>
  );
}
