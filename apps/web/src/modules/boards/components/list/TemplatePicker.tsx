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
import { useQuery } from '@tanstack/react-query';
import { useId, useMemo, useRef, useState, type SyntheticEvent } from 'react';
import { useBoardActions } from '../../actions';
import { errorDetail } from '../../errors';
import { BLANK_ID, pickerTemplates, templateCategories } from '../../list-model';
import { templatesQuery } from '../../requests';
import type { BoardTemplate } from '../../types';
import { BoardThumb } from './BoardThumb';

/**
 * The template picker (mockup `MODALS.boardTemplates`): categories on the left, a search and the
 * grid of templates on the right, Blank board first. "Use <name>" makes the board and opens it.
 * The built-in template content is the server's (`GET /board-templates`); this renders what it
 * returns.
 */
export function TemplatePicker({ onClose }: { onClose: () => void }) {
  const templates = useQuery(templatesQuery());
  const actions = useBoardActions();
  const all = useMemo(() => templates.data?.items ?? [], [templates.data]);
  const categories = useMemo(() => templateCategories(all), [all]);
  const [category, setCategory] = useState('All');
  const [search, setSearch] = useState('');
  const [chosen, setChosen] = useState<string>(BLANK_ID);
  const [error, setError] = useState<string | null>(null);
  const searchId = useId();
  const searchRef = useRef<HTMLInputElement | null>(null);

  const shown = useMemo(() => pickerTemplates(all, category, search), [all, category, search]);
  const selected: BoardTemplate | undefined = all.find((t) => t.id === chosen);
  // Before the list arrives Blank is the only choice, and it needs no template.
  const label = selected?.title ?? 'Blank board';

  const submit = (event: SyntheticEvent) => {
    event.preventDefault();
    setError(null);
    actions.createBoard(chosen === BLANK_ID ? {} : { template: chosen }, (failure) => {
      setError(errorDetail(failure, 'Could not create the board.'));
    });
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent
        initialFocus={searchRef}
        className="@min-[600px]:w-[min(900px,calc(100%-32px))]"
      >
        <form onSubmit={submit} className="flex min-h-0 flex-col">
          <DialogHeader>
            <DialogTitle>New board</DialogTitle>
            <DialogDescription>
              Pick a template, or start blank. Anyone in the company can use company templates.
            </DialogDescription>
          </DialogHeader>
          <div className="flex min-h-[380px] flex-col gap-4 px-5 py-4 min-[700px]:flex-row min-[700px]:gap-[18px]">
            <nav
              aria-label="Categories"
              className="flex flex-none flex-row flex-wrap gap-0.5 min-[700px]:w-42 min-[700px]:flex-col"
            >
              {categories.map((c) => (
                <button
                  key={c}
                  type="button"
                  aria-pressed={category === c}
                  onClick={() => {
                    setCategory(c);
                  }}
                  className={
                    category === c
                      ? 'cursor-pointer rounded-sm bg-accent-soft px-2.5 py-1.75 text-left font-medium text-accent-ink'
                      : 'cursor-pointer rounded-sm px-2.5 py-1.75 text-left font-medium text-fg-2 hover:bg-hover hover:text-fg'
                  }
                >
                  {c}
                </button>
              ))}
            </nav>
            <div className="flex min-w-0 flex-1 flex-col gap-3">
              <Input
                id={searchId}
                ref={searchRef}
                value={search}
                placeholder="Search templates"
                aria-label="Search templates"
                autoComplete="off"
                onChange={(event) => {
                  setSearch(event.target.value);
                }}
              />
              {templates.isPending && <p className="text-fg-3">Loading templates…</p>}
              {templates.isError && (
                <p role="alert" className="text-bad-ink">
                  Could not load the templates.{' '}
                  <button
                    type="button"
                    className="underline"
                    onClick={() => {
                      void templates.refetch();
                    }}
                  >
                    Retry
                  </button>
                </p>
              )}
              {templates.isSuccess && (
                <div
                  role="group"
                  aria-label="Templates"
                  className="grid max-h-[360px] grid-cols-[repeat(auto-fill,minmax(190px,1fr))] gap-3 overflow-auto p-0.5"
                >
                  {shown.map((t) => (
                    <button
                      key={t.id}
                      type="button"
                      aria-pressed={chosen === t.id}
                      onClick={() => {
                        setChosen(t.id);
                      }}
                      className={
                        chosen === t.id
                          ? 'flex cursor-pointer flex-col gap-1 rounded-[10px] border border-accent bg-accent-soft p-2 text-left text-[12.5px]'
                          : 'flex cursor-pointer flex-col gap-1 rounded-[10px] border border-line-2 p-2 text-left text-[12.5px] hover:bg-hover'
                      }
                    >
                      <span className="overflow-hidden rounded-sm border border-line">
                        <BoardThumb preview={t.preview} fileId={t.thumbnail_file_id} />
                      </span>
                      <b className="font-semibold">{t.title}</b>
                      <span className="text-fg-3">{t.description}</span>
                    </button>
                  ))}
                  {shown.length === 0 && (
                    <p className="col-span-full px-4 py-7 text-center text-fg-3">
                      No templates match.
                    </p>
                  )}
                </div>
              )}
            </div>
          </div>
          {error !== null && (
            <p role="alert" className="px-5 pb-2 text-sm text-bad-ink">
              {error}
            </p>
          )}
          <DialogFooter>
            <Button type="button" onClick={onClose}>
              Cancel
            </Button>
            <Button
              type="submit"
              variant="primary"
              disabled={actions.createPending || actions.writeState.disabled}
              title={actions.writeState.label ?? undefined}
            >
              Use {label}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
