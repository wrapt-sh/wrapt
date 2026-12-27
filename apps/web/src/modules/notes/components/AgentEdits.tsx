import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { editsQuery } from '../requests';
import { DEPENDENT_OPTIONS, useNoteDependents } from '../dependents';
import { pendingProposalsQuery } from '../proposals';
import { AppliedEdit } from './AppliedEdit';
import { ProposedEdit } from './ProposedEdit';

/**
 * The sidebar's Agent edits tab (ADR-0034, NTS-FR-113, 114; WK2b D11). Lazy: loaded when the tab
 * first opens. Its three queries are view-scoped dependents of the note's entity (D17): nothing
 * here exists until the entity has been read, and nothing outlives the view.
 */
export default function AgentEdits({ noteKey }: { noteKey: string }) {
  const open = useNoteDependents(noteKey);
  if (!open) return <p className="py-2 text-sm text-fg-2">Loading agent edits…</p>;
  return <Panel noteKey={noteKey} />;
}

function Panel({ noteKey }: { noteKey: string }) {
  const pending = useQuery({ ...pendingProposalsQuery(noteKey), ...DEPENDENT_OPTIONS });
  const edits = useQuery({ ...editsQuery(noteKey), ...DEPENDENT_OPTIONS });
  return (
    <div className="flex flex-col gap-4 py-2">
      <section aria-label="Proposed edits" className="flex flex-col gap-2">
        <h3 className="text-md font-semibold">Proposed</h3>
        {pending.data ? (
          pending.data.items.length === 0 ? (
            <p className="text-md text-fg-2">No proposed edits</p>
          ) : (
            pending.data.items.map((item) => (
              <ProposedEdit key={item.key} item={item} noteKey={noteKey} />
            ))
          )
        ) : pending.isError ? (
          <Failed what="proposed edits" onRetry={() => void pending.refetch()} />
        ) : (
          <p role="status" className="text-md text-fg-2">
            Loading proposed edits…
          </p>
        )}
      </section>
      <section aria-label="Applied edits" className="flex flex-col gap-2">
        <h3 className="text-md font-semibold">Applied</h3>
        {edits.data ? (
          edits.data.items.length === 0 ? (
            <p className="text-md text-fg-2">No agent edits yet</p>
          ) : (
            edits.data.items.map((edit) => (
              <AppliedEdit key={edit.id} noteKey={noteKey} edit={edit} />
            ))
          )
        ) : edits.isError ? (
          <Failed what="applied edits" onRetry={() => void edits.refetch()} />
        ) : (
          <p role="status" className="text-md text-fg-2">
            Loading applied edits…
          </p>
        )}
      </section>
    </div>
  );
}

function Failed({ what, onRetry }: { what: string; onRetry: () => void }) {
  return (
    <div className="flex items-center gap-2 text-md text-fg-2">
      <span role="alert">Could not load the {what}</span>
      <Button variant="ghost" size="sm" onClick={onRetry}>
        Retry
      </Button>
    </div>
  );
}
