import { auxKey } from '@wrapt/api-client/query';
import { Icon, Input } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Search } from 'lucide-react';
import { useEffect, useId, useRef, useState } from 'react';
import { usePluginEnabled } from '@/shell/sdk';
import type { BoardUi } from '../board-ui';
import { useBoardUiState } from '../ui-hooks';
import { searchWrapt, type WraptHit } from './wrapt-search';
import { kindLabel } from '../items/RefCard';

const DEBOUNCE_MS = 200;

/** The query text after a short pause in typing, so a search is not sent for every key. */
function useDebounced(value: string): string {
  const [settled, setSettled] = useState(value);
  useEffect(() => {
    const timer = setTimeout(() => {
      setSettled(value);
    }, DEBOUNCE_MS);
    return () => {
      clearTimeout(timer);
    };
  }, [value]);
  return settled;
}

/**
 * "Add Wrapt item" (BD4 T4): while the Card tool is active, a search box searches the company's
 * work through the shell search and puts the chosen entity on the board as a Wrapt card, at the
 * middle of the view. `/` focuses it. Choosing returns to the Select tool, as the other tools do.
 */
export function AddWraptItem({ ui }: { ui: BoardUi }) {
  const { tool, readOnly } = useBoardUiState(ui);
  const meetings = usePluginEnabled('meetings');
  const tasks = usePluginEnabled('tasks');
  const notes = usePluginEnabled('notes');
  const sources = [
    ...(tasks ? ['tasks'] : []),
    ...(notes ? ['notes'] : []),
    ...(meetings ? ['meetings'] : []),
  ];
  const [text, setText] = useState('');
  const query = useDebounced(text.trim());
  const input = useRef<HTMLInputElement>(null);
  const listId = useId();
  const active = tool === 'card' && !readOnly;

  const results = useQuery({
    queryKey: auxKey('boards', 'wrapt-search', query),
    queryFn: ({ signal }) => searchWrapt(query, signal),
    enabled: active && query !== '',
    staleTime: 10_000,
  });

  useEffect(() => {
    if (!active) return;
    const onKey = (event: KeyboardEvent): void => {
      if (event.key !== '/' || event.metaKey || event.ctrlKey || event.altKey) return;
      const target = event.target;
      if (target instanceof Element && target.closest('input, textarea, [contenteditable]')) return;
      event.preventDefault();
      input.current?.focus();
    };
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('keydown', onKey);
    };
  }, [active]);

  if (!active) return null;
  const hits: readonly WraptHit[] = results.data ?? [];
  const choose = (hit: WraptHit): void => {
    ui.addRefCard(hit.ref, ui.centre());
    ui.setTool('select');
    setText('');
  };
  return (
    <div
      data-bd-ui=""
      data-slot="add-wrapt-item"
      role="search"
      aria-label="Add Wrapt item"
      className="absolute top-3.5 left-1/2 z-10 flex w-[360px] -translate-x-1/2 flex-col gap-1 rounded-lg border border-line bg-surface p-2 shadow-md"
    >
      <div className="flex items-center gap-2 px-1 text-fg-2">
        <Icon icon={Search} size={14} />
        <Input
          ref={input}
          value={text}
          aria-label="Add Wrapt item"
          aria-controls={listId}
          placeholder={`Add Wrapt item: search ${sources.join(', ')}… (/)`}
          className="h-7 border-0 bg-transparent px-0 shadow-none"
          onChange={(event) => {
            setText(event.target.value);
          }}
          onKeyDown={(event) => {
            if (event.key === 'Escape') {
              event.stopPropagation();
              setText('');
              input.current?.blur();
            }
            if (event.key === 'Enter' && hits[0] !== undefined) choose(hits[0]);
          }}
        />
      </div>
      {query !== '' && (
        <ul id={listId} role="listbox" aria-label="Results" className="flex flex-col">
          {results.isError && <li className="px-2 py-1.5 text-sm text-fg-2">Search failed.</li>}
          {!results.isError && !results.isPending && hits.length === 0 && (
            <li className="px-2 py-1.5 text-sm text-fg-2">No results.</li>
          )}
          {hits.map((hit) => (
            <li key={hit.ref} role="option" aria-selected="false">
              <button
                type="button"
                className="flex w-full cursor-pointer items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] text-fg hover:bg-hover"
                onClick={() => {
                  choose(hit);
                }}
              >
                <span className="font-mono text-[11px] text-fg-3">{hit.ref}</span>
                <span className="min-w-0 flex-1 truncate">{hit.title}</span>
                <span className="text-[11.5px] text-fg-3">{kindLabel(hit.ref)}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
