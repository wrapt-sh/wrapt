import { newIdempotencyKey } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useMemo, useState } from 'react';
import { useNoteActions } from '../actions';
import { errorDetail } from '../errors';
import { childrenByParent, sortSpaces, subtreeKeys, type SpacePages } from '../tree-model';
import type { MoveNote, Space } from '../types';
import { canEdit } from './access';

/** The most places the list shows; the filter narrows the rest. */
const LIST_LIMIT = 300;

interface Choice {
  id: string;
  spaceId: string;
  /** The new parent's key; `null` for the top of the space. */
  parent: string | null;
  label: string;
  depth: number;
  disabled: boolean;
}

interface Pending {
  body: MoveNote;
  detail: string;
}

/**
 * "Move to…" (WK2b D6): the spaces and their pages as choices. The page and its descendants are
 * disabled. A move that changes who can see the page asks for a confirmation with the server's
 * own wording; "Move anyway" resends with `confirm_visibility_change`, Cancel sends nothing more.
 */
export default function MoveDialog({
  pageKey,
  title,
  fromSpaceId,
  spaces,
  pages,
  onClose,
}: {
  pageKey: string;
  title: string;
  fromSpaceId: string;
  spaces: readonly Space[];
  pages: ReadonlyMap<string, SpacePages>;
  onClose: () => void;
}) {
  const actions = useNoteActions();
  const [selected, setSelected] = useState<string | null>(null);
  const [filter, setFilter] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<Pending | null>(null);

  const { choices, truncated } = useMemo(() => {
    const blocked = new Set<string>();
    const own = pages.get(fromSpaceId);
    if (own?.state === 'ready') for (const key of subtreeKeys(own.nodes, pageKey)) blocked.add(key);
    const out: Choice[] = [];
    for (const space of sortSpaces(spaces)) {
      const writable = canEdit(space.my_role);
      out.push({
        id: `top:${space.id}`,
        spaceId: space.id,
        parent: null,
        label: `Top level of ${space.name}`,
        depth: 0,
        disabled: !writable,
      });
      const data = pages.get(space.id);
      if (data?.state !== 'ready') continue;
      const children = childrenByParent(data.nodes);
      const walk = (parentKey: string, depth: number): void => {
        for (const node of children.get(parentKey) ?? []) {
          out.push({
            id: `page:${node.key}`,
            spaceId: space.id,
            parent: node.key,
            label: node.title,
            depth,
            disabled: !writable || blocked.has(node.key),
          });
          walk(node.key, depth + 1);
        }
      };
      walk('', 1);
    }
    const needle = filter.trim().toLowerCase();
    const shown = needle === '' ? out : out.filter((c) => c.label.toLowerCase().includes(needle));
    return { choices: shown.slice(0, LIST_LIMIT), truncated: shown.length > LIST_LIMIT };
  }, [spaces, pages, fromSpaceId, pageKey, filter]);

  const send = (body: MoveNote) => {
    setError(null);
    actions.moveMutation.mutate(
      { key: pageKey, body, idempotencyKey: newIdempotencyKey() },
      {
        onSuccess: () => {
          onClose();
        },
        onError: (failure) => {
          const known = failure as { kind?: string };
          // 409 on a move that was not confirmed: the server names what changes. Also inside a space,
          // under or out of a shared page (NTS-FR-91).
          if (known.kind === 'conflict' && body.confirm_visibility_change !== true) {
            setConfirm({
              body,
              detail: errorDetail(failure, 'This move changes who can see the page.'),
            });
          } else {
            setError(errorDetail(failure, 'Could not move the page.'));
          }
        },
      },
    );
  };

  const submit = () => {
    const choice = choices.find((c) => c.id === selected);
    if (!choice) return;
    const body: MoveNote = { parent: choice.parent };
    if (choice.spaceId !== fromSpaceId) body.space_id = choice.spaceId;
    send(body);
  };

  const pending = actions.moveMutation.isPending;
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        {confirm ? (
          <>
            <DialogHeader>
              <DialogTitle>Change who can see this page?</DialogTitle>
              <DialogDescription>{confirm.detail}</DialogDescription>
            </DialogHeader>
            {error && (
              <p role="alert" className="px-5 text-sm text-bad-ink">
                {error}
              </p>
            )}
            <DialogFooter>
              <Button onClick={onClose}>Cancel</Button>
              <Button
                variant="primary"
                disabled={pending || actions.writeState.disabled}
                onClick={() => {
                  send({ ...confirm.body, confirm_visibility_change: true });
                }}
              >
                Move anyway
              </Button>
            </DialogFooter>
          </>
        ) : (
          <>
            <DialogHeader>
              <DialogTitle>Move {title}</DialogTitle>
              <DialogDescription>
                Choose the page it goes under, or the top level of a teamspace or of Private. It
                goes last among its new siblings.
              </DialogDescription>
            </DialogHeader>
            <div className="flex flex-col gap-2 px-5 py-3">
              <Input
                aria-label="Find a place"
                placeholder="Find a place"
                value={filter}
                onChange={(event) => {
                  setFilter(event.target.value);
                }}
              />
              <div
                role="radiogroup"
                aria-label="New place"
                className="flex max-h-72 flex-col overflow-y-auto rounded-md border border-line-2"
              >
                {choices.map((choice) => (
                  <label
                    key={choice.id}
                    style={{ paddingLeft: 8 + choice.depth * 14 }}
                    className="flex cursor-default items-center gap-2 py-1 pr-2 text-md has-checked:bg-hover has-disabled:opacity-50"
                  >
                    <input
                      type="radio"
                      name="move-target"
                      value={choice.id}
                      disabled={choice.disabled}
                      checked={selected === choice.id}
                      onChange={() => {
                        setSelected(choice.id);
                      }}
                    />
                    <span className="min-w-0 truncate">{choice.label}</span>
                  </label>
                ))}
                {choices.length === 0 && <p className="p-2 text-sm text-fg-2">No match.</p>}
              </div>
              {truncated && (
                <p className="text-sm text-fg-2">
                  Showing the first {String(LIST_LIMIT)} places. Type to narrow the list.
                </p>
              )}
            </div>
            {actions.writeState.label && (
              <p className="px-5 text-sm text-fg-2">{actions.writeState.label}</p>
            )}
            {error && (
              <p role="alert" className="px-5 text-sm text-bad-ink">
                {error}
              </p>
            )}
            <DialogFooter>
              <Button onClick={onClose}>Cancel</Button>
              <Button
                variant="primary"
                disabled={selected === null || pending || actions.writeState.disabled}
                onClick={submit}
              >
                Move
              </Button>
            </DialogFooter>
          </>
        )}
      </DialogContent>
    </Dialog>
  );
}
