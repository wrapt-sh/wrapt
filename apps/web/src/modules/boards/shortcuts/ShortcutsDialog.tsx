import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Kbd,
} from '@wrapt/ui';
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useMemo, useState } from 'react';
import { guardedMutationFn, notify } from '@/shell/sdk';
import { BOARD_KEYS, rebindProblem, resolveBoardKeys } from '../canvas/shortcuts';
import { errorDetail } from '../errors';
import { replaceShortcuts, shortcutsQuery } from './api';
import { chordParts, detectPlatform, eventToChord } from './chord';
import { useBoardOverlay } from './overlay';

/** The second spelling of a key that has two (`+` beside `=`, Backspace beside Delete). */
const ALIASES: ReadonlySet<string> = new Set(['zoom-in-plus', 'backspace']);
const ROWS = BOARD_KEYS.filter((entry) => !ALIASES.has(entry.id));

const BARE_ACTIVATION = new Set(['Enter', ' ']);

/**
 * Keyboard shortcuts (mockup `MODALS.boardShortcuts`): every board binding with its chord, Change
 * (press the new keys; Esc cancels), Reset per row and Reset all. A chord that clashes with another
 * board binding or the app, or that the browser keeps, is refused with a sentence under the list.
 * Saves go to `PATCH /api/v1/boards/shortcuts` (the whole map each time) and take effect at once on
 * every open board, as the board reads the same query.
 */
export function ShortcutsDialog({ onClose }: { onClose: () => void }) {
  const close = useBoardOverlay('shortcuts', onClose);
  const platform = useMemo(() => detectPlatform(), []);
  const client = useQueryClient();
  const query = useQuery(shortcutsQuery());
  const saved = query.data?.bindings;
  // Editing waits for the saved map: a save is the whole map, so one built from the defaults while
  // the read is pending or failed would wipe the person's other shortcuts.
  const ready = saved !== undefined;
  const keys = useMemo(() => resolveBoardKeys(saved, { platform }), [saved, platform]);
  const [recording, setRecording] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const save = useMutation({
    mutationFn: guardedMutationFn((bindings: Readonly<Record<string, string>>) =>
      replaceShortcuts(bindings),
    ),
    onSuccess: (result) => {
      client.setQueryData(shortcutsQuery().queryKey, result);
      setError(null);
    },
    onError: (failure: unknown) => {
      notify({
        title: 'Could not save the shortcut',
        description: errorDetail(failure, 'Try again.'),
      });
    },
  });

  /** The map that is saved now, narrowed to what is in force (an unusable saved entry is dropped). */
  const inForce = useMemo(() => {
    const map: Record<string, string> = {};
    for (const entry of keys) {
      const original = BOARD_KEYS.find((d) => d.id === entry.id);
      if (original && original.keys !== entry.keys) map[entry.id] = entry.keys;
    }
    return map;
  }, [keys]);
  const customCount = Object.keys(inForce).length;

  useEffect(() => {
    if (recording === null || !ready) return undefined;
    const id = recording;
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.isComposing) return;
      if (['Shift', 'Control', 'Alt', 'Meta'].includes(event.key)) return;
      const bare = !event.ctrlKey && !event.metaKey && !event.altKey && !event.shiftKey;
      // Tab and Enter or Space on a button keep working, so the keyboard is never trapped here.
      if (event.key === 'Tab') {
        setRecording(null);
        return;
      }
      if (bare && BARE_ACTIVATION.has(event.key) && event.target instanceof HTMLButtonElement) {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      if (event.key === 'Escape' && bare) {
        setRecording(null);
        return;
      }
      const chord = eventToChord(event, platform);
      if (chord === null) return;
      const current = keys.find((entry) => entry.id === id);
      if (current?.keys === chord) {
        setRecording(null);
        setError(null);
        return;
      }
      const problem = rebindProblem(id, chord, keys, { platform });
      if (problem !== null) {
        setError(problem);
        return;
      }
      setRecording(null);
      setError(null);
      save.mutate({ ...inForce, [id]: chord });
    };
    document.addEventListener('keydown', onKeyDown, true);
    return () => {
      document.removeEventListener('keydown', onKeyDown, true);
    };
  }, [recording, ready, keys, inForce, platform, save]);

  const reset = (id: string): void => {
    if (!ready) return;
    setError(null);
    save.mutate(Object.fromEntries(Object.entries(inForce).filter(([key]) => key !== id)));
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) close();
      }}
    >
      <DialogContent className="w-[min(520px,calc(100%-32px))]">
        <DialogHeader>
          <DialogTitle>Keyboard shortcuts</DialogTitle>
          <DialogDescription>
            Your own shortcuts for boards. They follow you to every board.
          </DialogDescription>
        </DialogHeader>
        <DialogBody>
          <ul
            aria-label="Board shortcuts"
            className="flex max-h-90 flex-col overflow-auto rounded-md border border-line"
          >
            {ROWS.map((row) => {
              const entry = keys.find((k) => k.id === row.id) ?? row;
              const active = recording === row.id;
              const custom = entry.keys !== row.keys;
              return (
                <li
                  key={row.id}
                  data-recording={active ? 'true' : undefined}
                  className={`flex items-center gap-2 border-b border-line py-1.5 pr-2 pl-3 text-md last:border-b-0 ${active ? 'bg-accent-soft' : ''}`}
                >
                  <span className="grow">{row.label}</span>
                  {active ? (
                    <span role="status" className="text-sm font-medium text-accent-ink">
                      Press a new shortcut
                    </span>
                  ) : (
                    <span className="inline-flex gap-0.75">
                      {chordParts(entry.keys, platform).map((part, i) => (
                        <Kbd key={`${part}-${String(i)}`}>{part}</Kbd>
                      ))}
                    </span>
                  )}
                  <Button
                    variant="ghost"
                    size="sm"
                    aria-label={`Change shortcut for ${row.label}`}
                    disabled={!ready || save.isPending}
                    onClick={() => {
                      setError(null);
                      setRecording(active ? null : row.id);
                    }}
                  >
                    {active ? 'Cancel' : 'Change'}
                  </Button>
                  <Button
                    variant="ghost"
                    size="sm"
                    aria-label={`Reset ${row.label} to default`}
                    disabled={!ready || !custom || save.isPending}
                    onClick={() => {
                      reset(row.id);
                    }}
                  >
                    Reset
                  </Button>
                </li>
              );
            })}
          </ul>
          {query.isError && !ready && (
            <div role="alert" className="mt-2 flex items-center gap-2 text-sm text-bad-ink">
              <span className="grow">
                Could not load your shortcuts, so they cannot be changed yet.
              </span>
              <Button
                size="sm"
                disabled={query.isFetching}
                onClick={() => {
                  void query.refetch();
                }}
              >
                Try again
              </Button>
            </div>
          )}
          {error !== null && (
            <span role="alert" className="text-sm text-bad-ink">
              {error}
            </span>
          )}
        </DialogBody>
        <DialogFooter>
          <Button
            variant="ghost"
            disabled={!ready || customCount === 0 || save.isPending}
            onClick={() => {
              setRecording(null);
              setError(null);
              save.mutate({});
            }}
          >
            Reset all
          </Button>
          <span className="grow" />
          <Button variant="primary" onClick={close}>
            Done
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
