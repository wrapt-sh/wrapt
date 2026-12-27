import {
  Button,
  Checkbox,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
  Menu,
  MenuContent,
  MenuItem,
  MenuSeparator,
  MenuTrigger,
} from '@wrapt/ui';
import { ApiError, newIdempotencyKey } from '@wrapt/api-client/query';
import { useQuery } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { useWriteState, guardedMutationFn } from '@/data/write-guard';
import { useShortcutScope } from '@/shell/keyboard/hooks';
import { useRouter } from '@tanstack/react-router';
import {
  deleteView,
  invalidateViews,
  renameView,
  saveView,
  viewsQuery,
  type SavedView,
} from './api';

export interface SavedViewMenuProps {
  collection: string;
  query: object;
  layout: object;
  onApply: (view: SavedView) => void;
}
type Editing = { mode: 'save' } | { mode: 'rename' | 'delete'; view: SavedView };
export function SavedViewMenu({ collection, query, layout, onApply }: SavedViewMenuProps) {
  const checkboxId = useId();
  const { api, user } = useRouter().options.context.shell;
  const views = useQuery(viewsQuery(api, collection));
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState<Editing>();
  const [name, setName] = useState('');
  const [shared, setShared] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const guard = useWriteState();
  useShortcutScope('overlay:saved-view', open || editing !== undefined);
  function edit(next: Editing) {
    setEditing(next);
    setName(next.mode === 'save' ? '' : next.view.name);
    setShared(false);
    setError(undefined);
  }
  async function submit() {
    if (!editing || busy) return;
    setBusy(true);
    setError(undefined);
    try {
      await guardedMutationFn(async () => {
        const key = newIdempotencyKey();
        if (editing.mode === 'save')
          await saveView(
            api,
            {
              collection,
              query,
              layout,
              name: name.trim(),
              shared: user.role !== 'guest' && shared,
            },
            key,
          );
        else if (editing.mode === 'rename') await renameView(api, editing.view, name.trim(), key);
        else await deleteView(api, editing.view, key);
      })(undefined);
      await invalidateViews(api, collection);
      setEditing(undefined);
    } catch (cause) {
      if (cause instanceof ApiError && cause.status === 412) {
        await invalidateViews(api, collection);
        setError('This view changed. Try again');
        // The next attempt uses the refreshed version while preserving the user's name.
        const fresh = await views.refetch();
        if (editing.mode !== 'save') {
          const view = fresh.data?.items.find((view) => view.id === editing.view.id);
          if (view) setEditing({ ...editing, view });
        }
      } else setError(cause instanceof Error ? cause.message : 'Could not save this view');
    } finally {
      setBusy(false);
    }
  }
  return (
    <>
      <Menu open={open} onOpenChange={setOpen}>
        <MenuTrigger render={<Button variant="ghost" size="sm" />}>Saved views</MenuTrigger>
        <MenuContent>
          {views.isError ? (
            <MenuItem
              onClick={() => {
                void views.refetch();
              }}
            >
              Retry saved views
            </MenuItem>
          ) : (
            views.data?.items.map((view) => (
              <div key={view.id}>
                <MenuItem
                  onClick={() => {
                    onApply(view);
                  }}
                >
                  {view.name}
                </MenuItem>
                {view.owner_id === user.id && (
                  <MenuItem
                    onClick={() => {
                      edit({ mode: 'rename', view });
                    }}
                  >
                    Rename {view.name}
                  </MenuItem>
                )}
                {(view.owner_id === user.id || (user.role === 'admin' && view.shared)) && (
                  <MenuItem
                    onClick={() => {
                      edit({ mode: 'delete', view });
                    }}
                  >
                    Delete {view.name}
                  </MenuItem>
                )}
              </div>
            ))
          )}
          <MenuSeparator />
          <MenuItem
            disabled={guard.disabled}
            onClick={() => {
              edit({ mode: 'save' });
            }}
          >
            Save current view
          </MenuItem>
        </MenuContent>
      </Menu>
      <Dialog
        open={editing !== undefined}
        onOpenChange={(value) => {
          if (!value) setEditing(undefined);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>
              {editing?.mode === 'delete'
                ? 'Delete view?'
                : editing?.mode === 'rename'
                  ? 'Rename view'
                  : 'Save current view'}
            </DialogTitle>
            <DialogDescription>
              {editing?.mode === 'delete'
                ? 'This removes the saved view.'
                : 'Keep these filters and layout for later.'}
            </DialogDescription>
          </DialogHeader>
          <form
            onSubmit={(event) => {
              event.preventDefault();
              void submit();
            }}
          >
            <DialogBody>
              {editing?.mode !== 'delete' && (
                <>
                  <label className="text-md" htmlFor="saved-view-name">
                    Name
                  </label>
                  <Input
                    id="saved-view-name"
                    value={name}
                    onChange={(event) => {
                      setName(event.target.value);
                    }}
                    maxLength={120}
                  />
                  {editing?.mode === 'save' && user.role !== 'guest' && (
                    <label htmlFor={checkboxId} className="flex items-center gap-2 text-md">
                      <Checkbox id={checkboxId} checked={shared} onCheckedChange={setShared} />
                      Share with the team
                    </label>
                  )}
                </>
              )}
              {error && (
                <p role="alert" className="text-md text-bad-ink">
                  {error}
                </p>
              )}
              {guard.label && <p className="text-md text-fg-2">{guard.label}</p>}
            </DialogBody>
            <DialogFooter>
              <Button
                variant="ghost"
                type="button"
                onClick={() => {
                  setEditing(undefined);
                }}
              >
                Cancel
              </Button>
              <Button
                type="submit"
                disabled={busy || guard.disabled || (editing?.mode !== 'delete' && !name.trim())}
              >
                {editing?.mode === 'delete'
                  ? 'Delete view'
                  : editing?.mode === 'rename'
                    ? 'Rename view'
                    : 'Save view'}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>
    </>
  );
}
