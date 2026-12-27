import { Pill } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { useEffect, useRef, useState } from 'react';
import {
  notify,
  useCurrentUser,
  useShortcut,
  useShortcutScope,
  type ShortcutBinding,
} from '@/shell/sdk';
import { policySentence } from '../format';
import { useDecisions } from '../hooks/useDecisions';
import { useRefTitles } from '../hooks/useRefTitles';
import { useReviews } from '../hooks/useReviews';
import type { Proposal } from '../proposals';
import { bulkAcceptable, isPatch, mentionedRefs, orderShown, type Shown } from '../review-model';
import { loopEntityQuery } from '../requests';
import { BulkAcceptDialog, RejectDialog } from './LazyDialogs';
import { ReviewCard } from './ReviewCard';
import { ReviewTable } from './ReviewTable';

const SCOPE = 'list:loops-review' as const;

/** The reviewers of a pending proposal, and admins (ADR-0090: the server decides). */
function mayDecideProposal(p: Proposal, me: { id: string; role: string }): boolean {
  return (
    p.state === 'pending' &&
    p.op == null &&
    !p.test &&
    p.decided_by !== 'policy' &&
    me.role !== 'guest' &&
    (me.role === 'admin' || p.reviewers.includes(me.id))
  );
}

/**
 * *Waiting for review* of a loop (mockup review section, D8, FR-37): the field proposals in one
 * table grouped by proposal, the others as post cards. The proposal's own state is the authority,
 * so a decided proposal leaves at once. Keys, while focus is in the section: `j`/`k` move between
 * proposals, `a` accepts, `e` edits a long text, `r` rejects, `⇧A` accepts the proposals like this
 * one when the loop applies results above a threshold. Nothing shows while nothing waits.
 *
 * `canDecide` (the loop's owner or an admin) is the screen's hint; the buttons follow each
 * proposal's reviewers, as the server decides who may.
 */
export function ReviewSection({ loopKey }: { loopKey: string; canDecide?: boolean }) {
  const me = useCurrentUser();
  const loop = useQuery(loopEntityQuery(loopKey));
  const decisions = useDecisions();
  const { shown } = useReviews(loopKey, decisions.hidden);
  const ordered = orderShown(shown);
  const patches = ordered.filter((s) => isPatch(s.proposal));
  const cards = ordered.filter((s) => !isPatch(s.proposal));

  const output = (loop.data?.detail.current ?? loop.data?.detail.draft)?.definition.output;
  const titles = useRefTitles(
    ordered.flatMap((s) => [
      ...(s.proposal.target_ref ? [s.proposal.target_ref] : []),
      ...mentionedRefs(s.proposal.rationale_md),
    ]),
  );

  const [selectedKey, setSelectedKey] = useState<string | undefined>(undefined);
  const [editing, setEditing] = useState<string | undefined>(undefined);
  // Only the key is kept: the proposal is read from the query each time, so a retry after a 412
  // carries the version that was read again.
  const [rejectingKey, setRejectingKey] = useState<string | undefined>(undefined);
  const rejecting =
    rejectingKey === undefined ? undefined : ordered.find((s) => s.proposal.key === rejectingKey);
  const setRejecting = (target: Shown | undefined): void => {
    setRejectingKey(target?.proposal.key);
  };
  const [bulk, setBulk] = useState<Shown[] | undefined>(undefined);
  const [inside, setInside] = useState(false);
  /** Keys move the selection and then its element takes the focus (an effect reads the DOM). */
  const [focusRequest, setFocusRequest] = useState<{ key: string } | undefined>(undefined);
  const elements = useRef(new Map<string, HTMLElement>());
  const root = useRef<HTMLElement>(null);

  useEffect(() => {
    if (focusRequest) elements.current.get(focusRequest.key)?.focus();
  }, [focusRequest]);

  const current = ordered.find((s) => s.proposal.key === selectedKey) ?? ordered[0];
  const mayDecide = (s: Shown): boolean => mayDecideProposal(s.proposal, me);

  useShortcutScope(SCOPE, inside && ordered.length > 0);
  const move = (step: 1 | -1): void => {
    if (!current) return;
    const next = ordered[ordered.indexOf(current) + step];
    if (!next) return;
    setSelectedKey(next.proposal.key);
    setFocusRequest({ key: next.proposal.key });
  };
  const neighbour = (s: Shown): string | undefined => {
    const at = ordered.indexOf(s);
    return (ordered[at + 1] ?? ordered[at - 1])?.proposal.key;
  };
  const acceptSelected = (): void => {
    if (!current || !mayDecide(current) || decisions.busy.has(current.proposal.key)) return;
    const next = neighbour(current);
    void decisions.approve(current).then((ok) => {
      if (ok) setSelectedKey(next);
    });
  };
  const acceptLikeThis = (): void => {
    if (!current || output?.policy !== 'direct_above') return;
    const items = bulkAcceptable(current, ordered, output.min_confidence).filter(mayDecide);
    if (items.length === 0) {
      notify({
        title: 'Nothing to accept together',
        description:
          'Select a proposal that changes one field, at or above the loop’s confidence threshold.',
      });
      return;
    }
    setBulk(items);
  };

  const binding = (
    id: string,
    keys: string,
    label: string,
    run: () => void,
    when?: () => boolean,
  ): ShortcutBinding => ({
    id: `loops.review.${id}`,
    keys,
    scope: SCOPE,
    group: 'Waiting for review',
    label,
    run,
    ...(when ? { when } : {}),
  });
  useShortcut(
    binding('next', 'j', 'Next proposal', () => {
      move(1);
    }),
  );
  useShortcut(
    binding('previous', 'k', 'Previous proposal', () => {
      move(-1);
    }),
  );
  useShortcut(binding('accept', 'a', 'Accept the proposal', acceptSelected));
  useShortcut(
    binding(
      'edit',
      'e',
      'Edit the text',
      () => {
        if (current) setEditing(current.proposal.key);
      },
      () => (current?.proposal.diff?.class === 'long_text' ? mayDecide(current) : false),
    ),
  );
  useShortcut(
    binding(
      'reject',
      'r',
      'Reject the proposal',
      () => {
        if (current) setRejecting(current);
      },
      () => (current ? mayDecide(current) : false),
    ),
  );
  useShortcut(binding('accept-like', 'shift+a', 'Accept all like this', acceptLikeThis));

  if (ordered.length === 0) return null;

  const register = (key: string, element: HTMLElement | null): void => {
    if (element) elements.current.set(key, element);
    else elements.current.delete(key);
  };

  return (
    <section
      ref={root}
      aria-label="Waiting for review"
      className="mb-5.5 flex flex-col gap-2.5"
      onFocus={() => {
        setInside(true);
      }}
      onBlur={(event) => {
        if (!root.current?.contains(event.relatedTarget)) setInside(false);
      }}
    >
      <div className="flex flex-wrap items-center gap-2">
        <h3 className="text-md font-semibold">Waiting for review</h3>
        <Pill variant="accent" data-testid="review-count">
          {String(ordered.length)}
        </Pill>
        <span className="flex-1" />
        {output ? <span className="text-sm text-fg-3">{policySentence(output)}</span> : null}
        <Link
          to="/inbox/$tab"
          params={{ tab: 'review' }}
          search={{ loop: loopKey } as never}
          className="text-sm text-fg-2 hover:text-fg hover:underline"
        >
          Open in review queue
        </Link>
      </div>
      {patches.length > 0 ? (
        <ReviewTable
          items={patches}
          selected={inside ? current?.proposal.key : undefined}
          titles={titles}
          decisions={decisions}
          mayDecide={mayDecide}
          onSelect={setSelectedKey}
          onReject={setRejecting}
          register={register}
        />
      ) : null}
      {cards.map((shownCard) => {
        const key = shownCard.proposal.key;
        return (
          <ReviewCard
            key={key}
            shown={shownCard}
            selected={inside && current?.proposal.key === key}
            editing={editing === key}
            titles={titles}
            decisions={decisions}
            canDecide={mayDecide(shownCard)}
            onSelect={() => {
              setSelectedKey(key);
            }}
            onEdit={(on) => {
              setEditing(on ? key : undefined);
            }}
            onReject={() => {
              setRejecting(shownCard);
            }}
            register={(element) => {
              register(key, element);
            }}
          />
        );
      })}
      {rejecting ? (
        <RejectDialog
          mode={isPatch(rejecting.proposal) ? 'reject' : 'discard'}
          busy={decisions.busy.has(rejecting.proposal.key)}
          onClose={() => {
            setRejecting(undefined);
          }}
          onConfirm={(reason, note) => {
            const target = rejecting;
            const next = neighbour(target);
            void decisions.reject(target, reason, note).then((ok) => {
              if (!ok) return;
              setRejecting(undefined);
              setSelectedKey(next);
            });
          }}
        />
      ) : null}
      {bulk ? (
        <BulkAcceptDialog
          items={bulk}
          titles={titles}
          busy={bulk.some((s) => decisions.busy.has(s.proposal.key))}
          onClose={() => {
            setBulk(undefined);
          }}
          onConfirm={() => {
            const items = bulk;
            void (async () => {
              for (const item of items) await decisions.approve(item);
              setBulk(undefined);
            })();
          }}
        />
      ) : null}
    </section>
  );
}
