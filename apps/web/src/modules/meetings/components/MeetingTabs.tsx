import { cn } from '@wrapt/ui';
import { type KeyboardEvent } from 'react';
import type { MeetingTab } from '../search-params';

const LABELS: Record<MeetingTab, string> = {
  summary: 'Summary',
  recording: 'Recording',
  transcript: 'Transcript',
  actions: 'Action items',
};

export const tabId = (base: string, tab: MeetingTab): string => `${base}-tab-${tab}`;
export const panelId = (base: string, tab: MeetingTab): string => `${base}-panel-${tab}`;

/**
 * The underlined `.ptabs` strip of the mockup (D23: `@wrapt/ui` Tabs are segmented, so this
 * one is the module's own): Summary, Recording (only with a recording), Transcript, Action items.
 * The count `n` is quiet; `hot` when an action item still waits for a person, or, on the
 * Transcript, when a search is active (the matching lines).
 */
export function MeetingTabs({
  base,
  tabs,
  current,
  counts,
  onSelect,
}: {
  base: string;
  /** The tabs this meeting has: Recording only with a stored recording. */
  tabs: readonly MeetingTab[];
  current: MeetingTab;
  counts: Partial<Record<MeetingTab, { n: number; hot: boolean }>>;
  onSelect: (tab: MeetingTab) => void;
}) {
  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>, index: number): void => {
    const last = tabs.length - 1;
    const next =
      event.key === 'ArrowRight'
        ? (index + 1) % tabs.length
        : event.key === 'ArrowLeft'
          ? (index + last) % tabs.length
          : event.key === 'Home'
            ? 0
            : event.key === 'End'
              ? last
              : undefined;
    const tab = next === undefined ? undefined : tabs[next];
    if (tab === undefined) return;
    event.preventDefault();
    onSelect(tab);
    document.getElementById(tabId(base, tab))?.focus();
  };
  return (
    <div
      role="tablist"
      aria-label="Meeting"
      className="flex gap-5.5 overflow-x-auto border-b border-line"
    >
      {tabs.map((tab, index) => {
        const selected = tab === current;
        const count = counts[tab];
        return (
          <button
            key={tab}
            type="button"
            role="tab"
            id={tabId(base, tab)}
            aria-selected={selected}
            aria-controls={panelId(base, tab)}
            tabIndex={selected ? 0 : -1}
            onClick={() => {
              onSelect(tab);
            }}
            onKeyDown={(event) => {
              onKeyDown(event, index);
            }}
            className={cn(
              '-mb-px inline-flex items-center gap-1.5 rounded-xs border-b-2 py-2 font-medium whitespace-nowrap -outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent',
              selected ? 'border-accent text-fg' : 'border-transparent text-fg-2 hover:text-fg',
            )}
          >
            {LABELS[tab]}
            {count && (
              <span
                {...(count.hot ? { 'data-hot': '' } : {})}
                className={cn('font-mono text-2xs', count.hot ? 'text-accent-ink' : 'text-fg-3')}
              >
                {count.n}
              </span>
            )}
          </button>
        );
      })}
    </div>
  );
}
