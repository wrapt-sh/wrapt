import { Button, DialogFooter } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useState } from 'react';
import { createInsight, updateInsight } from '../api';
import { STALE_MESSAGE, problemOf, type WriteProblem } from '../errors';
import type { AdHocQuery, SavedInsight } from '../types';

export interface SaveArgs {
  name: string;
  query: AdHocQuery;
  asNew: boolean;
}

/**
 * Saving an insight from an edit dialog: `PATCH` with its version as `If-Match` (the owner or an
 * admin), or `POST` of a copy ("Save as new"). The server's problems come back sorted for the form.
 */
export function useInsightSave(insight: SavedInsight, onSaved: (saved: SavedInsight) => void) {
  const [problem, setProblem] = useState<WriteProblem>();
  const mutation = useMutation({
    mutationFn: ({ name, query, asNew }: SaveArgs) =>
      asNew
        ? createInsight({
            kind: insight.kind,
            name,
            namespace: insight.namespace,
            query,
          })
        : updateInsight(insight, {
            ...(name === insight.name ? {} : { name }),
            query,
          }),
    onSuccess: onSaved,
    onError: (error) => {
      setProblem(problemOf(error));
    },
  });
  return {
    problem,
    busy: mutation.isPending,
    clear: () => {
      setProblem(undefined);
    },
    save: (args: SaveArgs) => {
      setProblem(undefined);
      mutation.mutate(args);
    },
  };
}

/** The notices a failed save shows: a stale version with "Reload", and sentences no field shows. */
export function SaveProblems({
  problem,
  onReload,
}: {
  problem: WriteProblem | undefined;
  onReload: () => void;
}) {
  if (!problem) return null;
  return (
    <>
      {problem.stale ? (
        <p
          role="alert"
          className="flex flex-wrap items-center gap-2 rounded-sm bg-sunken px-2.5 py-1.5 text-sm"
        >
          <span>{STALE_MESSAGE}</span>
          <Button type="button" size="sm" onClick={onReload}>
            Reload
          </Button>
        </p>
      ) : null}
      {problem.other.map((text) => (
        <p key={text} role="alert" className="text-sm text-bad-ink">
          {text}
        </p>
      ))}
    </>
  );
}

/** Cancel, "Save as new" (everyone) and "Save" (the owner or an admin). */
export function SaveFooter({
  canEdit,
  busy,
  onCancel,
  onSave,
}: {
  canEdit: boolean;
  busy: boolean;
  onCancel: () => void;
  onSave: (asNew: boolean) => void;
}) {
  return (
    <DialogFooter>
      <Button type="button" onClick={onCancel}>
        Cancel
      </Button>
      <Button
        type="button"
        disabled={busy}
        onClick={() => {
          onSave(true);
        }}
      >
        Save as new
      </Button>
      {canEdit ? (
        <Button
          type="button"
          variant="primary"
          disabled={busy}
          onClick={() => {
            onSave(false);
          }}
        >
          Save
        </Button>
      ) : null}
    </DialogFooter>
  );
}
