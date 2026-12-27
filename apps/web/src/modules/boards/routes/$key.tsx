import { createFileRoute } from '@tanstack/react-router';
import { lazy, Suspense } from 'react';
import { boardSearchSchema } from '../search-params';

// The board screen carries the engine, Yjs and the collaboration client: it loads on its own, so
// the module's route chunk stays small (budgets.json `mustBeLazy`).
const BoardScreen = lazy(() =>
  import('../components/shell/BoardScreen').then((m) => ({ default: m.BoardScreen })),
);

export const Route = createFileRoute('/boards/$key')({
  validateSearch: boardSearchSchema,
  component: BoardRoute,
});

/** `/boards/$key`: the board screen. */
function BoardRoute() {
  const { key } = Route.useParams();
  return (
    <Suspense
      fallback={
        <p role="status" className="px-5 pt-4 text-md text-fg-2">
          Loading…
        </p>
      }
    >
      <BoardScreen boardKey={key} />
    </Suspense>
  );
}
