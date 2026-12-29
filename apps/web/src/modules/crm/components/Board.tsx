import { toApiError } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
  Kanban,
  type KanbanMove,
} from '@wrapt/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { Suspense, useEffect, useMemo, useRef, useState } from 'react';
import {
  notify,
  PeoplePicker,
  usePeek,
  usePhoneLayout,
  useShortcut,
  useAwaitsAdminSetup,
  usePluginEnabled,
  useShortcutScope,
  useWriteState,
} from '@/shell/sdk';
import {
  boardColumnQuery,
  boardQuery,
  closeDeal,
  existingOf,
  moveDeal,
  patchDeal,
  pipelineQuery,
  reopenDeal,
} from '../api';
import { snapshotCompanyList } from '../hooks/useCompanyContext';
import { requestFocus } from '../hooks/useFocusIntent';
import { copyKey, writeClipboard } from '../model/copy';
import { DEAL_SHORTCUTS } from '../model/deal-shortcuts';
import { filterText, type CrmSearch } from '../search-params';
import type { DealCard as Card } from '../types';
import { useProjectCurrency } from '../use-project-currency';
import { layoutColumns, rankBetween, type ColumnView, type Pending } from './board-model';
import { BoardColumn } from './BoardColumn';
import { ColumnHeader } from './ColumnHeader';
import { DealCard } from './DealCard';
import { DealContextMenu } from './DealContextMenu';
import { LostReasonDialog, WonNextActionDialog, type NextActionsChoice } from './LostReasonDialog';

interface More {
  cards: Card[];
  /** `undefined` until the first page is fetched: the column's own `next_cursor` stands. */
  cursor?: string | null | undefined;
  loading: boolean;
  error?: string | undefined;
}

const cardId = (deal: string) => `crm-card-${deal}`;
/** Single keys must not fire while a button, menu or field has the focus. */
const keyboardTarget = () =>
  !document.activeElement?.closest('button,input,textarea,select,[role="menu"],[role="listbox"]');

/**
 * The Pipeline tab (CC4b S2): the board of the single sales pipeline, built on the shared Kanban
 * (pointer, keyboard sensor, announcements and the context menu as the non-drag way). The
 * Owner select is the layout's; the text filter lives here. Both are URL state (`owner`, `q`).
 */
export function Board({ search }: { search: CrmSearch }) {
  const q = filterText(search);
  const client = useQueryClient();
  const router = useRouter();
  const peek = usePeek();
  const write = useWriteState();
  // The next action is a Tasks task: Tasks off, no `n` binding and no next-action prompts (PL7).
  const tasks = usePluginEnabled('tasks');
  const phone = usePhoneLayout();
  const awaitsSetup = useAwaitsAdminSetup('crm');
  const board = useQuery(boardQuery({ q }));
  const pipeline = useQuery(pipelineQuery());
  const [more, setMore] = useState<Record<string, More>>({});
  const [pending, setPending] = useState<Record<string, Pending>>({});
  const [lost, setLost] = useState<Card | undefined>();
  const [won, setWon] = useState<Card | undefined>();
  const [conflict, setConflict] = useState<{ card: Card; existing: string } | undefined>();
  const [picker, setPicker] = useState<{ kind: 'stage' | 'owner'; card: Card } | undefined>();
  const [activeKey, setActiveKey] = useState<string | undefined>();
  const [filterOpen, setFilterOpen] = useState(false);
  const filterInput = useRef<HTMLInputElement>(null);
  const [now, setNow] = useState(() => new Date());

  // Pages appended by "Show more" belong to one filter; another filter starts over.
  const [moreQ, setMoreQ] = useState(q);
  const generation = useRef(0);
  if (moreQ !== q) {
    setMoreQ(q);
    setMore({});
  }
  useEffect(() => {
    generation.current += 1;
  }, [q]);
  // A fresh read moves "today" and re-reads the appended pages (below), so a write or a live change
  // does not send the viewer back to the first page.
  const [seen, setSeen] = useState(board.dataUpdatedAt);
  if (seen !== board.dataUpdatedAt) {
    setSeen(board.dataUpdatedAt);
    setNow(new Date());
  }
  const moreRef = useRef(more);
  moreRef.current = more;
  useEffect(() => {
    const stages = board.data?.stages;
    if (!stages) return;
    let current = true;
    for (const column of stages) {
      const loaded = moreRef.current[column.key];
      if (!loaded || loaded.loading || loaded.cards.length === 0) continue;
      if (!column.next_cursor) {
        // Everything fits on the first page now.
        setMore((m) => {
          const rest = { ...m };
          Reflect.deleteProperty(rest, column.key);
          return rest;
        });
        continue;
      }
      // The same range as before, read again from the end of the fresh first page.
      void client
        .query({
          ...boardColumnQuery(column.key, {
            q,
            cursor: column.next_cursor,
            limit: Math.min(200, loaded.cards.length),
          }),
          staleTime: 0,
        })
        .then((page) => {
          if (!current) return;
          setMore((m) =>
            m[column.key]
              ? {
                  ...m,
                  [column.key]: {
                    cards: page.cards,
                    cursor: page.next_cursor ?? null,
                    loading: false,
                  },
                }
              : m,
          );
        })
        .catch(() => undefined);
    }
    return () => {
      current = false;
    };
    // The appended pages are read again only when the board itself was.
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `more`, `q` and `client` are read through refs or are stable
  }, [board.dataUpdatedAt]);

  // The pipeline of the board read carries the pricing rule: the unit's wording, the currency and
  // the stages' win probabilities (the header's "N% win" and the weighted total of a drop).
  const rule = board.data?.pipeline ?? pipeline.data;
  const currency = useProjectCurrency();
  const probabilities = rule?.pricing?.stage_probabilities;
  const unit = rule?.pricing
    ? { singular: rule.pricing.unit_label, plural: rule.pricing.unit_label_plural }
    : undefined;
  const columns = useMemo<ColumnView[]>(
    () =>
      layoutColumns(
        board.data?.stages ?? [],
        Object.fromEntries(Object.entries(more).map(([key, m]) => [key, m.cards])),
        pending,
        probabilities,
      ),
    [board.data, more, pending, probabilities],
  );
  const cards = useMemo(() => columns.flatMap((c) => c.cards), [columns]);
  const byDeal = (deal: string | null | undefined) => cards.find((c) => c.deal === deal);
  const kindOf = (stage: string) => columns.find((c) => c.key === stage)?.kind;
  const hasMore = (column: ColumnView) =>
    (more[column.key] ? more[column.key]?.cursor : column.next_cursor) != null;

  // ---- writes -----------------------------------------------------------------------------

  const settle = async (
    card: Card,
    change: Pending,
    write: () => Promise<unknown>,
    verb: string,
  ) => {
    setPending((p) => ({ ...p, [card.deal]: change }));
    try {
      await write();
    } catch (error) {
      const problem = toApiError(error);
      const existing = existingOf(problem);
      if (existing && verb === 'reopen') setConflict({ card, existing });
      else
        notify({
          title: `Could not ${verb} ${card.company_name}`,
          description: problem.message,
        });
    } finally {
      setPending((p) => {
        const rest = { ...p };
        Reflect.deleteProperty(rest, card.deal);
        return rest;
      });
    }
  };

  /** What a card opens: its company, or its deal once the deal is closed. */
  const refOf = (card: Card) => (card.status === 'open' ? card.company : card.deal);
  /** The displayed card order, saved for "n / total" and J/K on the page the card leads to. */
  const snapshot = (peekKey?: string) =>
    snapshotCompanyList(cards.map(refOf), 'board', 'Pipeline', peekKey);

  const open = (card: Card) => {
    snapshot(refOf(card));
    void peek.open(refOf(card), {
      invoker: document.getElementById(cardId(card.deal)),
    });
  };

  const drop = (move: KanbanMove) => {
    if (write.disabled) return;
    const card = byDeal(move.itemId);
    const target = columns.find((c) => c.key === move.to);
    if (!card || !target) return;
    if (target.kind === 'open') {
      if (card.status !== 'open') {
        // A closed card returns on top of the column (the server ranks a reopened deal first).
        const top = target.cards[0];
        void settle(
          card,
          {
            stage: target.key,
            status: 'open',
            closed_at: null,
            lost_reason: null,
            ...rankOf(undefined, top?.rank),
          },
          () => reopenDeal(card.deal, { stage: target.key }, card.version),
          'reopen',
        );
        return;
      }
      const same = card.stage === target.key;
      const after = byDeal(move.afterId);
      const before = byDeal(move.beforeId);
      if (same && !after && !before) return;
      void settle(
        card,
        { stage: target.key, status: 'open', ...rankOf(after?.rank, before?.rank) },
        () =>
          moveDeal(
            card.deal,
            {
              ...(same ? {} : { stage: target.key }),
              ...(after ? { after: after.deal } : {}),
              ...(before ? { before: before.deal } : {}),
            },
            card.version,
          ),
        'move',
      );
      return;
    }
    if (card.stage === target.key) return;
    if (target.kind === 'lost') {
      setLost(card);
      return;
    }
    if (tasks && card.next_action) {
      setWon(card);
      return;
    }
    markWon(card);
  };

  /** A stage picked from the menu or the dialog: the drop rules apply (Lost asks why, Won asks). */
  const moveToStage = (card: Card, stageKey: string) => {
    // The current stage is a no-op: a lower card would jump to the top, and the first card would
    // be placed before itself.
    if (card.stage === stageKey) return;
    const column = columns.find((c) => c.key === stageKey);
    if (!column) return;
    drop({
      itemId: card.deal,
      from: card.stage,
      to: column.key,
      afterId: null,
      beforeId: column.kind === 'open' ? (column.cards[0]?.deal ?? null) : null,
    });
  };

  /** After "Mark done" in the menu: the drawer's next-action control, as the `n` binding. */
  const offerNextAction = (card: Card) => {
    requestFocus('next-action');
    open(card);
  };

  const changeOwner = (card: Card, ownerId: string | null) => {
    if (write.disabled) return;
    patchDeal(card.deal, { owner_id: ownerId }, card.version).catch((error: unknown) => {
      notify({
        title: `Could not change the owner of ${card.company_name}`,
        description: toApiError(error).message,
      });
    });
  };

  const markWon = (card: Card, next?: NextActionsChoice) => {
    setWon(undefined);
    const stage = columns.find((c) => c.kind === 'won');
    if (!stage) return;
    void settle(
      card,
      { stage: stage.key, status: 'won', closed_at: new Date().toISOString(), lost_reason: null },
      () =>
        closeDeal(
          card.deal,
          { outcome: 'won', ...(next ? { next_actions: next } : {}) },
          card.version,
        ),
      'close',
    );
  };

  const markLost = (card: Card, reason: string | null, next?: NextActionsChoice) => {
    setLost(undefined);
    const stage = columns.find((c) => c.kind === 'lost');
    if (!stage) return;
    void settle(
      card,
      {
        stage: stage.key,
        status: 'lost',
        closed_at: new Date().toISOString(),
        lost_reason: reason,
      },
      () =>
        closeDeal(
          card.deal,
          {
            outcome: 'lost',
            ...(reason ? { reason } : {}),
            ...(next ? { next_actions: next } : {}),
          },
          card.version,
        ),
      'close',
    );
  };

  const showMore = async (column: ColumnView) => {
    const cursor = more[column.key] ? more[column.key]?.cursor : column.next_cursor;
    if (!cursor) return;
    const current = more[column.key]?.cards ?? [];
    const issued = generation.current;
    setMore((m) => ({ ...m, [column.key]: { cards: current, cursor, loading: true } }));
    try {
      const page = await client.query({
        ...boardColumnQuery(column.key, { q, cursor }),
        staleTime: 0,
      });
      if (issued !== generation.current) return;
      setMore((m) => ({
        ...m,
        [column.key]: {
          cards: [...(m[column.key]?.cards ?? current), ...page.cards],
          cursor: page.next_cursor ?? null,
          loading: false,
        },
      }));
    } catch (error) {
      if (issued !== generation.current) return;
      setMore((m) => ({
        ...m,
        [column.key]: { cards: current, cursor, loading: false, error: toApiError(error).message },
      }));
    }
  };

  // ---- keyboard map (PRD-10 section 6) ---------------------------------------------------

  const pendingFocus = useRef(false);
  useEffect(() => {
    if (!pendingFocus.current || !activeKey) return;
    pendingFocus.current = false;
    document.getElementById(cardId(activeKey))?.focus();
  });
  const active = byDeal(activeKey);
  const activate = (deal: string | undefined) => {
    if (!deal) return;
    pendingFocus.current = true;
    setActiveKey(deal);
  };
  const step = (delta: number) => {
    const index = active ? cards.findIndex((c) => c.deal === active.deal) : -1;
    activate(cards[Math.max(0, Math.min(cards.length - 1, index + delta))]?.deal);
  };
  // Left and right keep the row in the neighbouring column.
  const sideways = (delta: number) => {
    if (!active) {
      step(1);
      return;
    }
    const from = columns.findIndex((c) => c.key === active.stage);
    const row = columns[from]?.cards.findIndex((c) => c.deal === active.deal) ?? 0;
    for (let at = from + delta; at >= 0 && at < columns.length; at += delta) {
      const column = columns[at];
      if (column && column.cards.length > 0) {
        activate(column.cards[Math.min(row, column.cards.length - 1)]?.deal);
        return;
      }
    }
  };
  useShortcutScope('list:crm');
  // While a dialog is open the board's single keys (and Esc, which clears the active card) rest.
  const overlayOpen =
    picker !== undefined || conflict !== undefined || lost !== undefined || won !== undefined;
  useShortcutScope('overlay:crm-board', overlayOpen);
  const bindings: {
    id: string;
    keys: string;
    label: string;
    needsCard?: boolean;
    quiet?: boolean;
    run: () => void;
  }[] = [
    {
      id: 'next',
      keys: 'j',
      label: 'Next card',
      run: () => {
        step(1);
      },
    },
    {
      id: 'previous',
      keys: 'k',
      label: 'Previous card',
      run: () => {
        step(-1);
      },
    },
    {
      id: 'down',
      keys: 'down',
      label: 'Next card (arrow)',
      run: () => {
        step(1);
      },
    },
    {
      id: 'up',
      keys: 'up',
      label: 'Previous card (arrow)',
      run: () => {
        step(-1);
      },
    },
    {
      id: 'left',
      keys: 'left',
      label: 'Card in the previous column',
      run: () => {
        sideways(-1);
      },
    },
    {
      id: 'right',
      keys: 'right',
      label: 'Card in the next column',
      run: () => {
        sideways(1);
      },
    },
    {
      id: 'open',
      keys: DEAL_SHORTCUTS.open.keys,
      label: 'Open card',
      needsCard: true,
      run: () => {
        if (active) open(active);
      },
    },
    {
      id: 'open-full-page',
      keys: DEAL_SHORTCUTS.openFullPage.keys,
      label: 'Open deal full page',
      needsCard: true,
      run: () => {
        if (!active) return;
        const ctx = snapshot();
        void router.navigate({
          to: '/crm/deals/$key',
          params: { key: active.deal },
          ...(ctx ? { search: { ctx } } : {}),
        });
      },
    },
    {
      id: 'copy-key',
      keys: DEAL_SHORTCUTS.copyKey.keys,
      label: 'Copy deal key',
      needsCard: true,
      run: () => {
        if (!active) return;
        void writeClipboard(copyKey(active)).then((result) => {
          notify({ title: result === 'Copied' ? `Copied ${active.deal}` : result });
        });
      },
    },
    {
      id: 'stage',
      keys: DEAL_SHORTCUTS.stage.keys,
      label: 'Change stage',
      needsCard: true,
      run: () => {
        if (active) setPicker({ kind: 'stage', card: active });
      },
    },
    {
      id: 'move',
      keys: 'm',
      label: 'Move card to a stage',
      needsCard: true,
      run: () => {
        if (active) setPicker({ kind: 'stage', card: active });
      },
    },
    {
      id: 'owner',
      keys: DEAL_SHORTCUTS.owner.keys,
      label: 'Change owner',
      needsCard: true,
      run: () => {
        if (active) setPicker({ kind: 'owner', card: active });
      },
    },
    // The next action and the comments live in the drawer.
    {
      id: 'next-action',
      keys: DEAL_SHORTCUTS.nextAction.keys,
      label: 'Set the next action',
      needsCard: true,
      run: () => {
        if (!active) return;
        requestFocus('next-action');
        open(active);
      },
    },
    {
      id: 'comment',
      keys: 'c',
      label: 'Comment on the company',
      needsCard: true,
      run: () => {
        if (!active) return;
        requestFocus('comment');
        open(active);
      },
    },
    {
      id: 'clear',
      keys: 'esc',
      label: 'Clear active card',
      needsCard: true,
      // Esc passes an open overlay; it must not clear the card the dialog will hand the focus back to.
      quiet: true,
      run: () => {
        pendingFocus.current = false;
        setActiveKey(undefined);
      },
    },
    {
      id: 'filter',
      keys: '/',
      label: 'Filter companies',
      run: () => {
        setFilterOpen(true);
        requestAnimationFrame(() => filterInput.current?.focus());
      },
    },
  ];

  // ---- filter in the URL --------------------------------------------------------------------

  const [text, setText] = useState(search.q ?? '');
  const [urlQ, setUrlQ] = useState(search.q);
  if (urlQ !== search.q) {
    setUrlQ(search.q);
    // The URL has the text without the space somebody has just typed after a word.
    if (text.trim() !== (search.q ?? '')) setText(search.q ?? '');
  }
  const navigateQ = (value: string) => {
    void router.navigate({
      to: '.',
      search: (previous: Record<string, unknown>) => {
        const next: Record<string, unknown> = { ...previous, q: value === '' ? undefined : value };
        for (const [k, v] of Object.entries(next))
          if (v === undefined) Reflect.deleteProperty(next, k);
        return next;
      },
      replace: true,
    } as never);
  };
  useEffect(() => {
    if (text === (search.q ?? '')) return;
    const timer = setTimeout(() => {
      navigateQ(text.trim());
    }, 250);
    return () => {
      clearTimeout(timer);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `navigateQ` only reads the router
  }, [text]);

  // A new filter loads a new board. The field stays where it is, with its focus and what is being
  // typed: the key makes it the same one in every return.
  const filterField = (filterOpen || text !== '') && (
    <div key="filter" className="flex items-center gap-2 px-6 pt-3">
      <Input
        ref={filterInput}
        type="search"
        aria-label="Filter companies"
        placeholder="Filter companies"
        className="max-w-xs"
        value={text}
        onChange={(event) => {
          setText(event.target.value);
        }}
        onKeyDown={(event) => {
          if (event.key === 'Escape') {
            event.preventDefault();
            event.stopPropagation();
            setText('');
            navigateQ('');
            setFilterOpen(false);
            event.currentTarget.blur();
          }
        }}
      />
    </div>
  );

  if (board.isPending)
    return (
      <>
        {filterField}
        <p role="status" className="px-6 py-4 text-fg-3">
          Loading the pipeline…
        </p>
      </>
    );
  if (board.isError)
    return (
      <>
        {filterField}
        <p role="alert" className="px-6 py-4 text-bad-ink">
          The pipeline could not be loaded.
        </p>
      </>
    );

  const stageName = (key: string | undefined) => columns.find((c) => c.key === key)?.name;
  const kanbanColumns = columns.map((column) => ({
    id: column.key,
    label: column.name,
    count: column.count,
    items: column.cards.map((card) => ({ id: card.deal, card })),
  }));
  const conflictStage = conflict ? stageName(byDeal(conflict.existing)?.stage) : undefined;

  return (
    <>
      {bindings
        .filter((binding) => tasks || binding.id !== 'next-action')
        .map((binding) => (
          <CrmKey
            key={binding.id}
            {...binding}
            when={() =>
              keyboardTarget() &&
              (!binding.needsCard || active !== undefined) &&
              !(binding.quiet && overlayOpen)
            }
          />
        ))}
      {filterField}
      {awaitsSetup && cards.length === 0 && q === undefined && (
        <p className="px-6 pt-3 text-md text-fg-2">An administrator can set up the CRM.</p>
      )}
      <fieldset
        id="crm-board"
        disabled={write.disabled}
        className="min-w-0 border-0 p-0"
        title={write.label ?? undefined}
      >
        <legend className="sr-only">Pipeline controls</legend>
        <Kanban
          columns={kanbanColumns}
          aria-label="Pipeline"
          className="auto-cols-[minmax(240px,1fr)] pb-6 max-md:auto-cols-[calc(100vw-64px)] max-md:snap-x max-md:snap-mandatory max-md:px-3 max-md:overscroll-x-contain"
          touchMenuTrigger={phone}
          disabled={write.disabled}
          itemLabel={(id) => byDeal(id)?.company_name ?? id}
          columnLabel={(id) => stageName(id) ?? id}
          canReorder={(id) => kindOf(id) === 'open' && !write.disabled}
          onMove={drop}
          renderItem={({ card }) => (
            <DealCard
              card={card}
              unit={unit}
              currency={currency}
              now={now}
              onOpen={open}
              id={cardId(card.deal)}
              active={activeKey === card.deal || (activeKey === undefined && card === cards[0])}
              onActivate={() => {
                setActiveKey(card.deal);
              }}
            />
          )}
          columnClassName="bg-col max-md:snap-center"
          itemClassName="cursor-default hover:bg-hover"
          renderItemContextMenu={({ card }, menu) => (
            <DealContextMenu
              card={card}
              menu={menu}
              stages={columns}
              onOpen={open}
              onStage={moveToStage}
              onOwner={changeOwner}
              onNextActionDone={offerNextAction}
              order={
                card.status === 'open' && !write.disabled
                  ? {
                      canMoveUp: menu.canMoveUp,
                      canMoveDown: menu.canMoveDown,
                      onMoveUp: () => {
                        menu.moveBy(-1);
                      },
                      onMoveDown: () => {
                        menu.moveBy(1);
                      },
                    }
                  : undefined
              }
            />
          )}
          renderColumnHeader={(column) => {
            const view = columns.find((c) => c.key === column.id);
            return view ? (
              <ColumnHeader
                column={view}
                currency={currency}
                winPercent={probabilities?.[view.key]}
                readOnly={write.disabled}
              />
            ) : null;
          }}
          renderColumnFooter={(column) => {
            const view = columns.find((c) => c.key === column.id);
            if (!view) return null;
            return (
              <BoardColumn
                column={view}
                hasMore={hasMore(view)}
                loading={more[view.key]?.loading ?? false}
                error={more[view.key]?.error}
                onShowMore={() => void showMore(view)}
                onAdd={
                  view.kind === 'open'
                    ? () => {
                        void router.navigate({
                          to: '.',
                          search: (previous: Record<string, unknown>) => ({
                            ...previous,
                            new: 1,
                            stage: view.key,
                          }),
                        } as never);
                      }
                    : undefined
                }
              />
            );
          }}
        />
      </fieldset>

      <LostReasonDialog
        open={lost !== undefined}
        company={lost?.company_name ?? ''}
        reasons={pipeline.data?.lost_reasons ?? []}
        hasNextAction={tasks && lost?.next_action != null}
        onSubmit={(reason, next) => {
          if (lost) markLost(lost, reason, next);
        }}
        onOpenChange={(next) => {
          if (!next) setLost(undefined);
        }}
      />
      <WonNextActionDialog
        open={won !== undefined}
        company={won?.company_name ?? ''}
        onSubmit={(next) => {
          if (won) markWon(won, next);
        }}
        onOpenChange={(next) => {
          if (!next) setWon(undefined);
        }}
      />

      <Dialog
        open={conflict !== undefined}
        onOpenChange={(next) => {
          if (!next) setConflict(undefined);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{conflict?.card.company_name} already has an open deal</DialogTitle>
          </DialogHeader>
          <DialogBody>
            <p className="text-md text-fg-2">
              A company has one open deal at a time
              {conflictStage ? `, and this one is in ${conflictStage}` : ''}. Move or close it
              before reopening this one.
            </p>
          </DialogBody>
          <DialogFooter>
            <Button
              onClick={() => {
                setConflict(undefined);
              }}
            >
              Close
            </Button>
            <Button
              variant="primary"
              onClick={() => {
                const target = conflict?.existing;
                setConflict(undefined);
                if (target) void peek.open(target);
              }}
            >
              Open the open deal
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      <Dialog
        open={picker !== undefined}
        onOpenChange={(next) => {
          if (!next) setPicker(undefined);
        }}
      >
        <DialogContent>
          {picker?.kind === 'stage' && (
            <>
              <DialogHeader>
                <DialogTitle>Move {picker.card.company_name}</DialogTitle>
              </DialogHeader>
              <DialogBody className="flex flex-col gap-1">
                {columns
                  .filter((c) => c.key !== picker.card.stage)
                  .map((column) => (
                    <Button
                      key={column.key}
                      variant="ghost"
                      className="justify-start"
                      onClick={() => {
                        const card = picker.card;
                        setPicker(undefined);
                        moveToStage(card, column.key);
                      }}
                    >
                      {column.name}
                    </Button>
                  ))}
              </DialogBody>
            </>
          )}
          {picker?.kind === 'owner' && (
            <>
              <DialogHeader>
                <DialogTitle>Owner of {picker.card.company_name}</DialogTitle>
              </DialogHeader>
              <DialogBody>
                <Suspense fallback={<p role="status">Loading people…</p>}>
                  <PeoplePicker
                    label="Owner"
                    value={picker.card.owner_id ?? null}
                    allowNone
                    noneLabel="Unassigned"
                    onChange={(id) => {
                      const card = picker.card;
                      setPicker(undefined);
                      changeOwner(card, id);
                    }}
                  />
                </Suspense>
              </DialogBody>
            </>
          )}
        </DialogContent>
      </Dialog>
    </>
  );
}

/** One binding of the board's keyboard map; the shortcut registry reads `run` and `when` afresh. */
function CrmKey({
  id,
  keys,
  label,
  run,
  when,
}: {
  id: string;
  keys: string;
  label: string;
  run: () => void;
  when: () => boolean;
}) {
  useShortcut({ id: `crm.${id}`, keys, label, group: 'CRM', scope: 'list:crm', when, run });
  return null;
}

/** `{ rank }` between two neighbours, or nothing when they are out of order. */
function rankOf(after?: string, before?: string): { rank?: string } {
  const rank = rankBetween(after, before);
  return rank === undefined ? {} : { rank };
}
