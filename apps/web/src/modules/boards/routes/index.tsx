import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { BoardsList } from '../components/list/BoardsList';
import { boardsSearchSchema } from '../search-params';

export const Route = createFileRoute('/boards/')({
  // `peek` and the other shell keys are the root route's; `new` is the list's own.
  validateSearch: boardsSearchSchema,
  component: BoardsRoute,
});

/** `/boards`: the list; `?new=1` opens the template picker. */
function BoardsRoute() {
  const search = Route.useSearch();
  const navigate = useNavigate();
  return (
    <BoardsList
      pickerOpen={search.new === 1}
      onPickerChange={(open) => {
        void navigate({ to: '/boards', search: open ? { new: 1 } : {}, replace: !open });
      }}
    />
  );
}
