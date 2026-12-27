import { createFileRoute, Outlet, useChildMatches } from '@tanstack/react-router';
import { LoopScreen } from '../components/LoopScreen';
import { LoopsLayout } from '../components/LoopsLayout';
import { loopSearchSchema } from '../search-params';

export const Route = createFileRoute('/loops/$key')({
  validateSearch: loopSearchSchema,
  component: LoopRoute,
});

/**
 * The split around one loop. Its run pages (`/loops/$key/runs/$run`) are children of this route
 * and take the detail pane; at the loop's own URL the pane shows the loop.
 */
function LoopRoute() {
  const { key } = Route.useParams();
  const search = Route.useSearch();
  const onRun = useChildMatches().length > 0;
  return (
    <LoopsLayout currentKey={key} search={search}>
      {onRun ? <Outlet /> : <LoopScreen loopKey={key} search={search} />}
    </LoopsLayout>
  );
}
