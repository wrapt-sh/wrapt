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
 * The ref search of "Attach…" (NTS-FR-70) over the editor services' `searchRefs`: debounced by
 * 150 ms, the request of the previous keystroke aborted. Loaded on first use. Enter or a click
 * picks the active hit; Escape closes.
 */
export default function AttachPicker({
  exclude,
  kind,
  placeholder,
  onPick,
  onClose,
}: {
  exclude: readonly string[];
  /** Keep only hits of this kind (`note`); all kinds when absent. */
  kind?: string;
  placeholder?: string;
  onPick: (ref: string) => void;
  onClose: () => void;
}) {
  // The search function is read through a ref: a new services object must not restart a search
  // in flight. The refs are compared by value for the same reason.
  const services = useEditorServices();
  const meetings = usePluginEnabled('meetings');
  const tasks = usePluginEnabled('tasks');
  const latest = useRef(services);
  useEffect(() => {
    latest.current = services;
  }, [services]);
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
  // A result that belongs to an older query is not shown.
  const current = result.q === q && q !== '';
  const hits = current ? result.hits : [];
  const failed = current && result.failed;

  useEffect(() => {
    if (q === '') return;
    const controller = new AbortController();
    const timer = setTimeout(() => {
      latest.current.searchRefs(q, controller.signal).then(
        (found) => {
          if (controller.signal.aborted) return;
          const skip = excludeKey.split(' ');
          setResult({
            q,
            hits: found.filter(
              (h) => !skip.includes(h.ref) && (kind === undefined || h.kind === kind),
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
  }, [q, excludeKey, kind]);

  const pick = (hit: Hit | undefined) => {
    if (hit) onPick(hit.ref);
  };
  const optionId = (i: number) => `${listId}-${String(i)}`;

  return (
    <div className="flex flex-col gap-1">
      <Input
        // eslint-disable-next-line jsx-a11y/no-autofocus
        autoFocus
        role="combobox"
        aria-label="Search for a ref"
        aria-expanded={hits.length > 0}
        aria-controls={listId}
        aria-activedescendant={hits.length > 0 ? optionId(active) : undefined}
        aria-autocomplete="list"
        autoComplete="off"
        placeholder={
          placeholder ??
          `Search ${[tasks ? 'tasks' : null, 'pages', meetings ? 'meetings' : null].filter((w) => w !== null).join(', ')}…`
        }
        value={text}
        onChange={(event) => {
          setText(event.target.value);
        }}
        onKeyDown={(event) => {
          event.stopPropagation();
          if (event.key === 'ArrowDown') {
            event.preventDefault();
            setActive((a) => Math.min(a + 1, hits.length - 1));
          } else if (event.key === 'ArrowUp') {
            event.preventDefault();
            setActive((a) => Math.max(a - 1, 0));
          } else if (event.key === 'Enter') {
            event.preventDefault();
            pick(hits[active]);
          } else if (event.key === 'Escape') {
            event.preventDefault();
            onClose();
          }
        }}
      />
      {failed && (
        <p role="alert" className="text-sm text-bad-ink">
          Could not search.
        </p>
      )}
      {hits.length > 0 && (
        <ul
          id={listId}
          role="listbox"
          aria-label="Matching refs"
          className="flex max-h-60 flex-col overflow-y-auto rounded-md border border-line-2 bg-surface p-1"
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
                pick(hit);
              }}
            >
              <span className="font-mono text-xs text-fg-2">{hit.ref}</span>
              <span className="min-w-0 flex-1 truncate">{hit.title}</span>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
