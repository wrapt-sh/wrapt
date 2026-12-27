import { Input } from '@wrapt/ui';
import { useEffect, useId, useRef, useState } from 'react';
import { useEditorServices, usePluginEnabled } from '@/shell/sdk';

interface Hit {
  ref: string;
  title: string;
  kind: string;
}

const DEBOUNCE_MS = 150;

/**
 * A ref search over the editor services' `searchRefs` (debounced by 150 ms, the request of the
 * previous keystroke aborted). `accept` keeps only the refs the field takes (the Task field takes
 * `T-` refs). The input keeps focus; arrows move, Enter or a click picks, Escape closes.
 */
export function RefSearch({
  label,
  accept = () => true,
  exclude = [],
  placeholder,
  autoFocus = true,
  onPick,
  onClose,
}: {
  label: string;
  accept?: (hit: Hit) => boolean;
  exclude?: readonly string[];
  placeholder?: string;
  autoFocus?: boolean;
  onPick: (hit: Hit) => void;
  onClose?: () => void;
}) {
  const services = useEditorServices();
  const meetings = usePluginEnabled('meetings');
  const tasks = usePluginEnabled('tasks');
  const notes = usePluginEnabled('notes');
  const sources = [
    ...(tasks ? ['tasks'] : []),
    ...(notes ? ['notes'] : []),
    ...(meetings ? ['meetings'] : []),
  ];
  const latest = useRef({ services, accept, tasks });
  useEffect(() => {
    latest.current = { services, accept, tasks };
  });
  const excludeKey = exclude.join(' ');
  const listId = useId();
  const [text, setText] = useState('');
  const [result, setResult] = useState<{ q: string; hits: Hit[]; failed: boolean }>({
    q: '',
    hits: [],
    failed: false,
  });
  const [active, setActive] = useState(0);
  const q = text.trim();
  const current = result.q === q && q !== '';
  const hits = current ? result.hits : [];

  useEffect(() => {
    if (q === '') return;
    const controller = new AbortController();
    const timer = setTimeout(() => {
      latest.current.services.searchRefs(q, controller.signal).then(
        (found) => {
          if (controller.signal.aborted) return;
          const skip = excludeKey.split(' ');
          setResult({
            q,
            hits: found.filter(
              (h) =>
                !skip.includes(h.ref) &&
                (latest.current.tasks || (h.kind !== 'task' && !/^T-\d+$/.test(h.ref))) &&
                latest.current.accept(h),
            ),
            failed: false,
          });
          setActive(0);
        },
        () => {
          if (!controller.signal.aborted) setResult({ q, hits: [], failed: true });
        },
      );
    }, DEBOUNCE_MS);
    return () => {
      clearTimeout(timer);
      controller.abort();
    };
  }, [q, excludeKey]);

  const optionId = (i: number) => `${listId}-${String(i)}`;
  return (
    <div className="flex flex-col gap-1">
      <Input
        // eslint-disable-next-line jsx-a11y/no-autofocus
        autoFocus={autoFocus}
        role="combobox"
        aria-label={label}
        aria-expanded={hits.length > 0}
        aria-controls={listId}
        aria-activedescendant={hits.length > 0 ? optionId(active) : undefined}
        aria-autocomplete="list"
        autoComplete="off"
        placeholder={placeholder ?? `Search ${sources.join(', ')}…`}
        value={text}
        onChange={(event) => {
          setText(event.target.value);
        }}
        onKeyDown={(event) => {
          if (event.key === 'ArrowDown') {
            event.preventDefault();
            setActive((a) => Math.min(a + 1, hits.length - 1));
          } else if (event.key === 'ArrowUp') {
            event.preventDefault();
            setActive((a) => Math.max(a - 1, 0));
          } else if (event.key === 'Enter') {
            const hit = hits[active];
            if (hit) {
              event.preventDefault();
              onPick(hit);
            }
          } else if (event.key === 'Escape' && onClose) {
            event.preventDefault();
            event.stopPropagation();
            onClose();
          }
        }}
      />
      {current && result.failed ? (
        <p role="alert" className="text-sm text-bad-ink">
          Could not search.
        </p>
      ) : null}
      {current && !result.failed && hits.length === 0 ? (
        <p className="text-sm text-fg-3">No match.</p>
      ) : null}
      {hits.length > 0 ? (
        <ul
          id={listId}
          role="listbox"
          aria-label={`${label}: matches`}
          className="flex max-h-48 flex-col overflow-y-auto rounded-md border border-line-2 bg-surface p-1"
        >
          {hits.map((hit, i) => (
            // The input keeps focus (aria-activedescendant); options take pointer clicks.
            // eslint-disable-next-line jsx-a11y/click-events-have-key-events
            <li
              key={hit.ref}
              id={optionId(i)}
              role="option"
              aria-selected={i === active}
              className="flex cursor-default items-center gap-2 rounded-sm px-2 py-1 text-md aria-selected:bg-hover"
              onMouseDown={(event) => {
                event.preventDefault();
              }}
              onClick={() => {
                onPick(hit);
              }}
            >
              <span className="font-mono text-xs text-fg-2">{hit.ref}</span>
              <span className="min-w-0 flex-1 truncate">{hit.title}</span>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}
