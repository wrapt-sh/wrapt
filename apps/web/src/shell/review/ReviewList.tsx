import { useVirtualRows } from '@wrapt/ui';
import {
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type RefObject,
} from 'react';
import { EntityChip } from '@/shell/entity/EntityChip';
import { useShortcutScope, useShortcuts } from '@/shell/keyboard/hooks';
import type { Proposal } from './api';
import { groupBySource, identifies } from './model';
import { ReviewRow } from './ReviewRow';

interface Entry {
  proposal: Proposal;
  header: { source: string; count: number } | undefined;
}
const height = (entry: Entry | undefined) => (entry?.header ? 164 : 128);

export function ReviewList({
  rows,
  selectedKey,
  scrollRef,
  onFirstVisible,
}: {
  rows: readonly Proposal[];
  selectedKey: string | undefined;
  scrollRef: RefObject<HTMLDivElement | null>;
  onFirstVisible: (key: string | undefined) => void;
}) {
  const listRef = useRef<HTMLDivElement>(null);
  const [focusKey, setFocusKey] = useState<string>();
  const pendingFocus = useRef(false);
  const hadFocus = useRef(false);
  const previousIndex = useRef(0);
  const entries = useMemo(
    () =>
      groupBySource(rows).flatMap<Entry>(({ source, rows }) =>
        rows.map((proposal, index) => ({
          proposal,
          header: index === 0 ? { source, count: rows.length } : undefined,
        })),
      ),
    [rows],
  );
  const index = Math.max(
    0,
    entries.findIndex(({ proposal }) => proposal.key === focusKey),
  );
  const virtual = useVirtualRows({
    count: entries.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: (index) => height(entries[index]),
    activeIndex: index,
  });
  const offsets: number[] = [];
  let offset = 0;
  for (const entry of entries) {
    offsets.push(offset);
    offset += height(entry);
  }
  // The hook retains keyboard focus; retain the URL selection independently as well.
  const selectedIndex = selectedKey
    ? entries.findIndex((entry) => identifies(entry.proposal, selectedKey))
    : -1;
  const rendered =
    virtual.virtual &&
    selectedIndex >= 0 &&
    !virtual.items.some(({ index }) => index === selectedIndex)
      ? [
          ...virtual.items,
          {
            index: selectedIndex,
            key: selectedIndex,
            start: offsets[selectedIndex] ?? 0,
            size: height(entries[selectedIndex]),
          },
        ].sort((a, b) => a.index - b.index)
      : virtual.items;
  function focusRow(nextIndex: number) {
    const bounded = Math.max(0, Math.min(entries.length - 1, nextIndex));
    const entry = entries[bounded];
    if (!entry) return;
    setFocusKey(entry.proposal.key);
    pendingFocus.current = true;
    virtual.scrollToIndex(bounded);
  }
  useLayoutEffect(() => {
    if (
      focusKey &&
      !entries.some(({ proposal }) => proposal.key === focusKey) &&
      hadFocus.current &&
      entries.length
    ) {
      focusRow(Math.min(previousIndex.current, entries.length - 1));
      return;
    }
    previousIndex.current = index;
    if (!pendingFocus.current) return;
    const key = entries[index]?.proposal.key;
    const element = [
      ...(listRef.current?.querySelectorAll<HTMLElement>('[data-proposal-key]') ?? []),
    ].find((element) => element.dataset.proposalKey === key);
    element?.querySelector<HTMLElement>('[data-review-link]')?.focus();
    pendingFocus.current = false;
  });
  const isListFocused = () => !!listRef.current?.contains(document.activeElement);
  useShortcutScope('list:review');
  useShortcuts([
    {
      id: 'shell.review.j',
      keys: 'j',
      label: 'Next proposal',
      scope: 'list:review',
      group: 'Review',
      when: isListFocused,
      run: () => {
        focusRow(index + 1);
      },
    },
    {
      id: 'shell.review.k',
      keys: 'k',
      label: 'Previous proposal',
      scope: 'list:review',
      group: 'Review',
      when: isListFocused,
      run: () => {
        focusRow(index - 1);
      },
    },
  ]);
  function keyDown(event: KeyboardEvent) {
    if (event.altKey || event.ctrlKey || event.metaKey || event.nativeEvent.isComposing) return;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      focusRow(index + (event.key === 'ArrowDown' ? 1 : -1));
    }
  }
  return (
    <div
      ref={scrollRef}
      className="h-[calc(100dvh-210px)] min-h-60 overflow-y-auto"
      onScroll={(event) => {
        const top = event.currentTarget.scrollTop;
        const visible = entries.find((entry, index) => (offsets[index] ?? 0) + height(entry) > top);
        onFirstVisible(top > 0 ? visible?.proposal.key : undefined);
      }}
    >
      <div
        role="list"
        ref={listRef}
        aria-label="Review proposals"
        onFocusCapture={() => {
          hadFocus.current = true;
        }}
        onBlurCapture={(event) => {
          if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget))
            hadFocus.current = false;
        }}
        className="relative"
        style={virtual.virtual ? { height: virtual.totalSize } : undefined}
      >
        {rendered.map(({ index: entryIndex, start, size }) => {
          const entry = entries[entryIndex];
          if (!entry) return null;
          const style = virtual.virtual
            ? { position: 'absolute' as const, width: '100%', top: start, height: size }
            : undefined;
          return (
            <ReviewRow
              key={entry.proposal.key}
              proposal={entry.proposal}
              index={entryIndex}
              count={rows.length}
              selected={selectedKey !== undefined && identifies(entry.proposal, selectedKey)}
              active={entryIndex === index}
              header={
                entry.header && (
                  <div className="flex h-9 items-center border-b border-line bg-sunken px-3">
                    <h3 className="flex min-w-0 items-center gap-2 text-sm font-medium text-fg-2">
                      {entry.header.source === 'user' ? (
                        'People'
                      ) : (
                        <EntityChip refId={entry.header.source} />
                      )}
                      <span className="shrink-0 font-normal tabular-nums">
                        {entry.header.count} {entry.header.count === 1 ? 'proposal' : 'proposals'}
                      </span>
                    </h3>
                  </div>
                )
              }
              onKeyDown={keyDown}
              onFocus={() => {
                setFocusKey(entry.proposal.key);
              }}
              style={style}
            />
          );
        })}
      </div>
    </div>
  );
}
