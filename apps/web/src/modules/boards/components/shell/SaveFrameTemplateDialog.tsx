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
import { frameTemplatesQuery, saveFrameAsTemplate } from '../../requests';
import type { BoardRecord } from '../../types';
import { DEFAULT_CATEGORY, templateProblems } from './SaveAsTemplateDialog';

/** One submission: the template payload and its `Idempotency-Key`. */
interface TemplateSend {
  body: { frame_id: string; title: string; category: string; description: string };
  key: string;
}

/**
 * Save a frame as a template (BD7c2): the frame, its children and the connectors inside it become
 * a company frame template over `POST /boards/{key}:saveFrameAsTemplate`. The frame and the board
 * stay as they are. The dialog is the one of Save as template, for a frame: the title starts as
 * the frame's, the category suggests the categories already in use, and the server decides who may
 * save (the board's owner).
 */
export function SaveFrameTemplateDialog({
  boardKey,
  frameId,
  frameTitle,
  onClose,
}: {
  boardKey: string;
  frameId: string;
  frameTitle: string;
  onClose: () => void;
}) {
  const saved = useQuery(frameTemplatesQuery());
  const categories = useMemo(
    () =>
      Array.from(new Set((saved.data?.items ?? []).map((t) => t.category))).filter(
        (c) => c !== DEFAULT_CATEGORY,
      ),
    [saved.data],
  );
  const [title, setTitle] = useState(frameTitle);
  const [category, setCategory] = useState(DEFAULT_CATEGORY);
  const [description, setDescription] = useState('');
  const [shown, setShown] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const id = useId();
  const listId = `${id}-categories`;
  const problems = templateProblems({ title, category, description });

  const save = useMutation({
    // The payload and the key are fixed when the form is sent, so an automatic retry repeats the
    // same request.
    mutationFn: guardedMutationFn((send: TemplateSend) =>
      saveFrameAsTemplate(boardKey, send.body, send.key),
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
      body: {
        frame_id: frameId,
        title: title.trim(),
        category: category.trim(),
        description,
      },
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
              The frame “{frameTitle}” and what is inside it become a company frame template. The
              board stays as it is.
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
