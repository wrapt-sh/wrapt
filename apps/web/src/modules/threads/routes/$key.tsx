import { createFileRoute, useNavigate } from '@tanstack/react-router';
import { ThreadsFrame } from '../components/ThreadsFrame';
import { SubagentView } from '../components/SubagentView';
import { ThreadView } from '../components/ThreadView';
import { threadSearchSchema } from '../search-params';

export const Route = createFileRoute('/threads/$key')({
  validateSearch: threadSearchSchema,
  component: ThreadRoute,
});

function ThreadRoute() {
  const { key } = Route.useParams();
  const { mode, subagent } = Route.useSearch();
  const navigate = useNavigate({ from: Route.fullPath });
  return (
    <ThreadsFrame>
      {subagent !== undefined ? (
        <SubagentView threadKey={key} subagentId={subagent} />
      ) : (
        <ThreadView
          threadKey={key}
          mode={mode}
          onModeChange={(next) => {
            void navigate({ search: (previous) => ({ ...previous, mode: next }), replace: true });
          }}
        />
      )}
    </ThreadsFrame>
  );
}
