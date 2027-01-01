import { Button, useVirtualRows } from '@wrapt/ui';
import { ArrowDown } from 'lucide-react';
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import type { Thread } from '../types';
import { ApprovalCard } from './ApprovalCard';
import { AgentMessage, Reasoning, UserMessage } from './MessageRows';
import { PlanPanel } from './PlanPanel';
import { Provisioning, ProvisionBlock } from './Provisioning';
import { SubagentCard } from './SubagentCard';
import { ErrorCard, PrCard, PreviewCard, SystemNote, TurnLine } from './SystemCards';
import type { Timeline as TimelineData, TimelineRow } from './timeline';
import { FileCard, ToolCard } from './ToolCards';

const STICK_PX = 40;
/** The row height before it is measured. */
const ESTIMATE_PX = 72;

function Row({ row, thread, canAnswer }: { row: TimelineRow; thread: Thread; canAnswer: boolean }) {
  switch (row.kind) {
    case 'user':
      return <UserMessage row={row} thread={thread} canTalk={canAnswer} />;
    case 'agent':
      return <AgentMessage row={row} agent={thread.agent} />;
    case 'reasoning':
      return <Reasoning row={row} />;
    case 'tool':
      return <ToolCard row={row} threadKey={thread.key} />;
    case 'file':
      return <FileCard row={row} threadKey={thread.key} />;
    case 'approval':
      return <ApprovalCard row={row} threadKey={thread.key} canAnswer={canAnswer} />;
    case 'subagent':
      return <SubagentCard row={row} threadKey={thread.key} canAnswer={canAnswer} />;
    case 'preview':
      return <PreviewCard row={row} threadKey={thread.key} />;
    case 'turn':
      return <TurnLine status={row.status} error={row.error} />;
    case 'system':
      switch (row.card) {
        case 'pr':
          return <PrCard row={row} />;
        case 'error':
          return <ErrorCard text={row.text} thread={thread} failure={thread.failure} />;
        default:
          return <SystemNote row={row} />;
      }
  }
}

/**
 * The conversation (mockup `.convo-body`): rows in order, the plan pinned on top, the machine's
 * steps or the queue line at the end. It follows new rows while the reader is at the bottom;
 * when the reader has scrolled up, a "New messages" pill brings them back.
 */
export function Conversation({
  thread,
  timeline,
  canAnswer,
  settled = true,
  footer,
}: {
  thread: Thread;
  timeline: TimelineData;
  canAnswer: boolean;
  /** The history has loaded: only then can "no error row" be told from "not loaded yet". */
  settled?: boolean;
  footer?: ReactNode;
}) {
  const scroller = useRef<HTMLDivElement>(null);
  const atBottom = useRef(true);
  const windowBox = useRef<HTMLDivElement>(null);
  const [unseen, setUnseen] = useState(false);
  /** Height of what sits above the window in the scroller (the plan panel). */
  const [margin, setMargin] = useState(0);
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const rows = timeline.rows;
  // Rows holding interaction state stay mounted when scrolled away: a pending approval (its
  // denial draft lives in the card) and the row with the focus.
  const pinned = useMemo(() => {
    const keep: number[] = [];
    rows.forEach((r, index) => {
      if (
        (r.kind === 'approval' && r.status === 'pending') ||
        (r.kind === 'subagent' && r.approvals.some((a) => a.status === 'pending')) ||
        r.id === focusedId
      )
        keep.push(index);
    });
    return keep;
  }, [rows, focusedId]);
  const win = useVirtualRows({
    count: rows.length,
    getScrollElement: () => scroller.current,
    estimateSize: () => ESTIMATE_PX,
    measure: true,
    scrollMargin: margin,
    getItemKey: (index) => rows[index]?.id ?? index,
    pinned,
  });
  const virtual = win.virtual;
  const last = timeline.rows.at(-1);
  const signature = `${String(timeline.rows.length)}:${last?.id ?? ''}:${last?.kind === 'agent' ? String(last.text.length) : ''}`;

  /** Scrolls to the end; in a window the last row is brought in first so that it is measured. */
  const pinToBottom = (): void => {
    const el = scroller.current;
    if (!el) return;
    if (virtual && rows.length > 0) win.scrollToIndex(rows.length - 1, { align: 'end' });
    el.scrollTop = el.scrollHeight;
  };

  const toBottom = (): void => {
    pinToBottom();
    atBottom.current = true;
    setUnseen(false);
  };

  useLayoutEffect(() => {
    if (atBottom.current) {
      pinToBottom();
    } else {
      setUnseen(true);
    }
    // The signature stands for "something was added or grew".
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [signature]);
  // Measuring changes the height of the window; at the bottom the view stays on the end.
  useLayoutEffect(() => {
    if (!virtual || !atBottom.current) return;
    const el = scroller.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [virtual, win.totalSize]);
  // The window's rows are positioned from the top of their box, which sits below the plan.
  useLayoutEffect(() => {
    const el = scroller.current;
    const box = windowBox.current;
    if (!virtual || !el || !box) return;
    const next = Math.round(
      box.getBoundingClientRect().top - el.getBoundingClientRect().top + el.scrollTop,
    );
    setMargin((m) => (m === next ? m : next));
  }, [virtual, win.totalSize, timeline.plan]);
  useEffect(() => {
    atBottom.current = true;
  }, [thread.key]);

  const showError =
    settled &&
    thread.status === 'failed' &&
    !timeline.rows.some((r) => r.kind === 'system' && r.card === 'error');
  const failure = thread.failure ?? null;

  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      <div
        ref={scroller}
        data-testid="conversation-scroll"
        className="flex min-h-0 flex-1 flex-col gap-3.5 overflow-y-auto px-5.5 py-4.5"
        onFocus={(event) => {
          if (!virtual) return;
          const index = Number(event.target.closest<HTMLElement>('[data-index]')?.dataset['index']);
          setFocusedId(rows[index]?.id ?? null);
        }}
        onBlur={() => {
          if (virtual) setFocusedId(null);
        }}
        onScroll={(event) => {
          const el = event.currentTarget;
          atBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight <= STICK_PX;
          if (atBottom.current) setUnseen(false);
        }}
      >
        <ProvisionBlock thread={thread} />
        {timeline.plan && timeline.plan.length > 0 ? <PlanPanel plan={timeline.plan} /> : null}
        {rows.length > 0 ? (
          // One element structure in both modes (a keyed wrapper per row inside one box), so a
          // row keeps its state when the list crosses the virtual threshold.
          <div
            ref={windowBox}
            className={virtual ? 'relative' : 'flex flex-col gap-3.5'}
            style={virtual ? { height: win.totalSize, flexShrink: 0 } : undefined}
          >
            {virtual
              ? win.items.map((item) => {
                  const row = rows[item.index];
                  if (!row) return null;
                  return (
                    <div
                      key={row.id}
                      data-index={item.index}
                      ref={win.measureElement}
                      className={item.index === rows.length - 1 ? undefined : 'pb-3.5'}
                      style={{
                        position: 'absolute',
                        top: 0,
                        left: 0,
                        width: '100%',
                        transform: `translateY(${String(item.start - margin)}px)`,
                      }}
                    >
                      <Row row={row} thread={thread} canAnswer={canAnswer} />
                    </div>
                  );
                })
              : rows.map((row) => (
                  <div key={row.id}>
                    <Row row={row} thread={thread} canAnswer={canAnswer} />
                  </div>
                ))}
          </div>
        ) : null}
        {showError ? (
          <ErrorCard
            text={failure?.detail ?? 'The thread failed.'}
            thread={thread}
            failure={failure}
          />
        ) : null}
        <Provisioning thread={thread} />
        {footer}
      </div>
      {unseen ? (
        <Button
          size="sm"
          variant="primary"
          className="absolute bottom-3 left-1/2 -translate-x-1/2 shadow-md"
          onClick={toBottom}
        >
          <ArrowDown aria-hidden="true" className="size-3.5" />
          New messages
        </Button>
      ) : null}
    </div>
  );
}
