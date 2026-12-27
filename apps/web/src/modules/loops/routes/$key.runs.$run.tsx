import { createFileRoute } from '@tanstack/react-router';
import { RunScreen } from '../components/RunScreen';
import { runSearchSchema } from '../search-params';

export const Route = createFileRoute('/loops/$key/runs/$run')({
  validateSearch: runSearchSchema,
  component: RunRoute,
});

/** The run page; the loop's route around it supplies the list beside it. */
function RunRoute() {
  const { key, run } = Route.useParams();
  return <RunScreen loopKey={key} run={run} />;
}
