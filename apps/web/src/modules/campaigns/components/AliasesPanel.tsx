import { toApiError } from '@wrapt/api-client/query';
import { Button, Input } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { notify } from '@/shell/sdk';
import {
  addAlias,
  aliasesQuery,
  dismissUnmappedAnswer,
  mapUnmappedAnswer,
  removeAlias,
  unmappedAnswersQuery,
} from '../api';
import { formatDay } from '../model';
import type { Campaign } from '../types';
import { actionErrorText } from './action-error';
import { TablePanel, TD, TH } from './ListParts';

/**
 * The answers that point at this campaign ("How did you hear about us?" answers a person typed,
 * normalised) and the queue of answers nothing matched (CMP-FR-21): add or remove an alias, map a
 * queued answer to this campaign or dismiss it. A reader sees the aliases and no queue; the server
 * stays the authority, a refusal is shown as text.
 */
export function AliasesPanel({ campaign, editable }: { campaign: Campaign; editable: boolean }) {
  const id = useId();
  const aliases = useQuery(aliasesQuery(campaign.key));
  const queue = useQuery({ ...unmappedAnswersQuery(), enabled: editable });
  const [draft, setDraft] = useState('');
  const [problem, setProblem] = useState<string>();

  const fail = (e: unknown): void => {
    if (toApiError(e).status === 403) notify({ title: actionErrorText(e) });
    setProblem(actionErrorText(e));
  };
  const add = useMutation({
    mutationFn: (answer: string) => addAlias(campaign.key, answer),
    onSuccess: () => {
      setDraft('');
    },
    onError: fail,
  });
  const remove = useMutation({
    mutationFn: (answer: string) => removeAlias(campaign.key, answer),
    onError: fail,
  });
  const map = useMutation({
    mutationFn: (answer: string) => mapUnmappedAnswer({ answer, campaign: campaign.key }),
    onError: fail,
  });
  const dismiss = useMutation({
    mutationFn: (answer: string) => dismissUnmappedAnswer(answer),
    onError: fail,
  });
  const busy = add.isPending || remove.isPending || map.isPending || dismiss.isPending;

  return (
    <section aria-label="Aliases" className="flex flex-col gap-2.5">
      <div className="flex items-baseline gap-2">
        <h3 className="text-[13px] font-semibold">Aliases</h3>
        <span className="flex-1" />
        <span className="text-[12px] text-fg-3">
          Answers that count a person for this campaign when they say how they heard about us
        </span>
      </div>

      {aliases.isPending ? (
        <p role="status" className="text-md text-fg-3">
          Loading aliases…
        </p>
      ) : aliases.isError ? (
        <div role="alert" className="flex items-center gap-2 text-md text-bad-ink">
          Could not load the aliases.
          <Button
            size="sm"
            onClick={() => {
              void aliases.refetch();
            }}
          >
            Try again
          </Button>
        </div>
      ) : aliases.data.length === 0 ? (
        <p className="text-sm text-fg-3">No answers are mapped to this campaign yet.</p>
      ) : (
        <ul aria-label="Mapped answers" className="flex flex-wrap gap-1.5">
          {aliases.data.map((alias) => (
            <li
              key={alias.answer}
              className="flex items-center gap-1 rounded-sm border border-line px-2 py-0.5 text-[12.5px]"
            >
              <span>{alias.answer}</span>
              <span className="text-[11.5px] text-fg-3">
                {alias.created_by.name}, {formatDay(alias.created_at)}
              </span>
              {editable ? (
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={busy}
                  aria-label={`Remove the alias ${alias.answer}`}
                  onClick={() => {
                    setProblem(undefined);
                    remove.mutate(alias.answer);
                  }}
                >
                  Remove
                </Button>
              ) : null}
            </li>
          ))}
        </ul>
      )}

      {editable ? (
        <form
          className="flex gap-2"
          onSubmit={(event) => {
            event.preventDefault();
            setProblem(undefined);
            if (draft.trim() !== '') add.mutate(draft.trim());
          }}
        >
          <Input
            id={`${id}-alias`}
            aria-label="New alias"
            className="flex-1"
            value={draft}
            placeholder="An answer to map to this campaign, e.g. Dev Weekly newsletter"
            onChange={(event) => {
              setDraft(event.target.value);
            }}
          />
          <Button type="submit" disabled={busy || draft.trim() === ''}>
            Add alias
          </Button>
        </form>
      ) : null}

      {editable ? (
        <div className="flex flex-col gap-1.5">
          <h4 className="text-sm font-medium text-fg-2">Unmapped answers</h4>
          {queue.isPending ? (
            <p role="status" className="text-sm text-fg-3">
              Loading unmapped answers…
            </p>
          ) : queue.isError ? (
            <p role="alert" className="text-sm text-bad-ink">
              Could not load the unmapped answers.
            </p>
          ) : (
            <TablePanel>
              <table aria-label="Unmapped answers" className="w-full border-collapse text-[12.5px]">
                <thead>
                  <tr>
                    <th className={TH}>Answer</th>
                    <th className={`${TH} text-right`}>Times</th>
                    <th className={TH}>Last seen</th>
                    <th className={TH}>
                      <span className="sr-only">Actions</span>
                    </th>
                  </tr>
                </thead>
                <tbody>
                  {queue.data.length === 0 ? (
                    <tr>
                      <td colSpan={4} className="px-2.5 py-4 text-center text-fg-3">
                        Every answer is mapped or dismissed.
                      </td>
                    </tr>
                  ) : (
                    queue.data.map((row) => (
                      <tr key={row.answer} className="group/row">
                        <td className={TD}>{row.answer}</td>
                        <td className={`${TD} text-right font-mono`}>{row.count}</td>
                        <td className={`${TD} text-fg-2`}>{formatDay(row.last_seen)}</td>
                        <td className={`${TD} text-right`}>
                          <span className="flex justify-end gap-1">
                            <Button
                              size="sm"
                              disabled={busy}
                              aria-label={`Map ${row.answer} to ${campaign.key}`}
                              onClick={() => {
                                setProblem(undefined);
                                map.mutate(row.answer);
                              }}
                            >
                              Map to this campaign
                            </Button>
                            <Button
                              size="sm"
                              variant="ghost"
                              disabled={busy}
                              aria-label={`Dismiss ${row.answer}`}
                              onClick={() => {
                                setProblem(undefined);
                                dismiss.mutate(row.answer);
                              }}
                            >
                              Dismiss
                            </Button>
                          </span>
                        </td>
                      </tr>
                    ))
                  )}
                </tbody>
              </table>
            </TablePanel>
          )}
        </div>
      ) : null}

      {problem ? (
        <p role="alert" className="text-[12.5px] text-bad-ink">
          {problem}
        </p>
      ) : null}
    </section>
  );
}
