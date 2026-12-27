import { newIdempotencyKey } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
  Textarea,
} from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useId, useMemo, useState, type ReactNode, type SyntheticEvent } from 'react';
import { guardedMutationFn, notify } from '@/shell/sdk';
import { invalidateBoardData, invalidateBoardTemplates } from '../../invalidation';
import { errorDetail } from '../../errors';
import { templateCategories } from '../../list-model';
import { saveAsTemplate, templatesQuery } from '../../requests';
import type { BoardRecord } from '../../types';

export const TEMPLATE_TITLE_MAX = 255;
export const TEMPLATE_CATEGORY_MAX = 64;
export const TEMPLATE_DESCRIPTION_MAX = 10_000;
/** The category of a company template when none is chosen (the server's default). */
export const DEFAULT_CATEGORY = 'Company';

/** One submission: the template payload and its `Idempotency-Key`. */
interface TemplateSend {
  body: { title: string; category: string; description: string };
  key: string;
}

/** What is wrong with the form, by field; empty when it can be sent. */
export function templateProblems(form: {
  title: string;
  category: string;
  description: string;
}): Partial<Record<'title' | 'category' | 'description', string>> {
  const problems: Partial<Record<'title' | 'category' | 'description', string>> = {};
  const title = form.title.trim();
  if (title === '') problems.title = 'Enter a title.';
  else if (title.length > TEMPLATE_TITLE_MAX) {
    problems.title = `Use at most ${String(TEMPLATE_TITLE_MAX)} characters.`;
  }
  const category = form.category.trim();
  if (category === '') problems.category = 'Enter a category.';
  else if (category.length > TEMPLATE_CATEGORY_MAX) {
    problems.category = `Use at most ${String(TEMPLATE_CATEGORY_MAX)} characters.`;
  }
  if (form.description.length > TEMPLATE_DESCRIPTION_MAX) {
    problems.description = `Use at most ${String(TEMPLATE_DESCRIPTION_MAX)} characters.`;
  }
  return problems;
}

/**
 * Save as template (BRD-FR-62): copies the board as a company template over
 * `POST /boards/{key}:saveAsTemplate`. The board itself stays as it is; the template shows under
 * the Templates filter and in the picker. The category suggests the picker's categories and takes
 * a new one. Only the owner and admins see the entry in the board menu, and the server decides.
 */
export function SaveAsTemplateDialog({
  board,
  onClose,
}: {
  board: BoardRecord;
  onClose: () => void;
}) {
  const templates = useQuery(templatesQuery());
  const categories = useMemo(
    () => templateCategories(templates.data?.items ?? []).filter((c) => c !== 'All'),
    [templates.data],
  );
  const [title, setTitle] = useState(board.title);
  const [category, setCategory] = useState(DEFAULT_CATEGORY);
  const [description, setDescription] = useState(board.description);
  const [shown, setShown] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const id = useId();
  const listId = `${id}-categories`;
  const problems = templateProblems({ title, category, description });

  const save = useMutation({
    // The payload and the key are fixed when the form is sent, so an automatic retry repeats the
    // same request.
    mutationFn: guardedMutationFn((send: TemplateSend) =>
      saveAsTemplate(board.key, send.body, send.key),
    ),
    onSuccess: (template: BoardRecord) => {
      invalidateBoardData();
      invalidateBoardTemplates();
      notify({ title: `Saved “${template.title}” as a template` });
      onClose();
    },
    onError: (failure: unknown) => {
      setError(errorDetail(failure, 'Could not save the template.'));
    },
  });

  const submit = (event: SyntheticEvent): void => {
    event.preventDefault();
    setShown(true);
    setError(null);
    if (Object.keys(problems).length > 0 || save.isPending) return;
    save.mutate({
      body: { title: title.trim(), category: category.trim(), description },
      key: newIdempotencyKey(),
    });
  };
  const shownProblem = (field: keyof typeof problems): string | undefined =>
    shown ? problems[field] : undefined;

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent>
        <form onSubmit={submit} noValidate className="contents">
          <DialogHeader>
            <DialogTitle>Save as template</DialogTitle>
            <DialogDescription>
              A copy of “{board.title}” becomes a company template. The board stays as it is.
            </DialogDescription>
          </DialogHeader>
          <DialogBody>
            <Field id={`${id}-title`} label="Title" problem={shownProblem('title')}>
              <Input
                id={`${id}-title`}
                value={title}
                aria-invalid={shownProblem('title') !== undefined}
                aria-describedby={shownProblem('title') ? `${id}-title-problem` : undefined}
                onChange={(event) => {
                  setTitle(event.target.value);
                }}
              />
            </Field>
            <Field id={`${id}-category`} label="Category" problem={shownProblem('category')}>
              <Input
                id={`${id}-category`}
                list={listId}
                value={category}
                aria-invalid={shownProblem('category') !== undefined}
                aria-describedby={shownProblem('category') ? `${id}-category-problem` : undefined}
                onChange={(event) => {
                  setCategory(event.target.value);
                }}
              />
              <datalist id={listId}>
                {[DEFAULT_CATEGORY, ...categories.filter((c) => c !== DEFAULT_CATEGORY)].map(
                  (name) => (
                    <option key={name} value={name} />
                  ),
                )}
              </datalist>
            </Field>
            <Field
              id={`${id}-description`}
              label="Description"
              problem={shownProblem('description')}
            >
              <Textarea
                id={`${id}-description`}
                rows={3}
                value={description}
                aria-invalid={shownProblem('description') !== undefined}
                aria-describedby={
                  shownProblem('description') ? `${id}-description-problem` : undefined
                }
                onChange={(event) => {
                  setDescription(event.target.value);
                }}
              />
            </Field>
            {error !== null && (
              <p role="alert" className="text-sm text-bad-ink">
                {error}
              </p>
            )}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={save.isPending}>
              {save.isPending ? 'Saving…' : 'Save template'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

function Field({
  id,
  label,
  problem,
  children,
}: {
  id: string;
  label: string;
  problem: string | undefined;
  children: ReactNode;
}) {
  return (
    <div className="flex flex-col gap-1.5">
      <label htmlFor={id} className="text-sm font-medium text-fg-2">
        {label}
      </label>
      {children}
      {problem !== undefined && (
        <p id={`${id}-problem`} className="text-sm text-bad-ink">
          {problem}
        </p>
      )}
    </div>
  );
}
