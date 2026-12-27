import { Button, Icon, Input } from '@wrapt/ui';
import { Plus, X } from 'lucide-react';
import { useId, useState } from 'react';
import { EntityChip, useCurrentUser } from '@/shell/sdk';
import { canEditContext } from '../permissions';
import { addContext, removeContext } from '../requests';
import type { Thread } from '../types';
import { RefSearch } from './RefSearch';
import { chipState, Faint, Section } from './Section';
import { usePaneWrite } from './write';

function AddForm({ thread, onClose }: { thread: Thread; onClose: () => void }) {
  const [picked, setPicked] = useState<{ ref: string; title: string } | null>(null);
  const [note, setNote] = useState('');
  const noteId = useId();
  const add = usePaneWrite(
    'Could not add the reference',
    (vars: { ref: string; note: string }, key) =>
      addContext(thread.key, { ref: vars.ref, ...(vars.note ? { note: vars.note } : {}) }, key),
    onClose,
  );
  return (
    <div className="mt-2 flex flex-col gap-2">
      {picked ? (
        <div className="flex items-center gap-2 text-md">
          <EntityChip refId={picked.ref} title={picked.title} />
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label="Choose another reference"
            onClick={() => {
              setPicked(null);
            }}
          >
            <Icon icon={X} />
          </Button>
        </div>
      ) : (
        <RefSearch
          label="Search for a reference"
          exclude={thread.context.map((c) => c.entity.ref)}
          onPick={(hit) => {
            setPicked({ ref: hit.ref, title: hit.title });
          }}
          onClose={onClose}
        />
      )}
      {picked ? (
        <div className="flex flex-col gap-1">
          <label htmlFor={noteId} className="text-sm font-medium">
            Note
          </label>
          <Input
            id={noteId}
            value={note}
            maxLength={1000}
            autoComplete="off"
            placeholder="Why it matters (optional)"
            onChange={(event) => {
              setNote(event.target.value);
            }}
          />
        </div>
      ) : null}
      <div className="flex gap-2">
        <Button
          type="button"
          size="sm"
          variant="primary"
          disabled={!picked || add.isPending}
          onClick={() => {
            if (picked) add.mutate({ ref: picked.ref, note: note.trim() });
          }}
        >
          Add
        </Button>
        <Button type="button" size="sm" onClick={onClose}>
          Cancel
        </Button>
      </div>
    </div>
  );
}

/** Context: the references the agent was given, with a note each; add with the ref picker. */
export function RefsSection({ thread }: { thread: Thread }) {
  const viewer = useCurrentUser();
  const editable = canEditContext(thread, viewer);
  const [adding, setAdding] = useState(false);
  const remove = usePaneWrite('Could not remove the reference', (id: string, key) =>
    removeContext(thread.key, id, key),
  );
  return (
    <Section title="Context">
      {thread.context.length === 0 ? <Faint>Nothing attached</Faint> : null}
      <ul className="flex flex-col gap-1.5">
        {thread.context.map((item) => (
          <li key={item.id} className="flex flex-col gap-0.5">
            <div className="flex items-center gap-1">
              <span className="min-w-0 flex-1">
                <EntityChip
                  refId={item.entity.ref}
                  title={item.entity.title ?? undefined}
                  state={chipState(item.entity.state)}
                />
              </span>
              {editable ? (
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  aria-label={`Remove ${item.entity.ref}`}
                  disabled={remove.isPending}
                  onClick={() => {
                    remove.mutate(item.id);
                  }}
                >
                  <Icon icon={X} />
                </Button>
              ) : null}
            </div>
            {item.note ? <span className="text-sm text-fg-2">{item.note}</span> : null}
          </li>
        ))}
      </ul>
      {editable && !adding ? (
        <Button
          type="button"
          variant="ghost"
          size="sm"
          className="mt-1.5 -ml-2"
          onClick={() => {
            setAdding(true);
          }}
        >
          <Icon icon={Plus} />
          Add context
        </Button>
      ) : null}
      {editable && adding ? (
        <AddForm
          thread={thread}
          onClose={() => {
            setAdding(false);
          }}
        />
      ) : null}
    </Section>
  );
}
