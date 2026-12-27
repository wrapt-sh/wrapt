import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { isInsideEditorSurface, RichTextEditor, type EditorHostServices } from '@wrapt/editor';
import { Button, Markdown, cn } from '@wrapt/ui';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import {
  Suspense,
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type FocusEvent,
  type RefObject,
} from 'react';
import { EntityChip, searchPeople, usePeek, useWriteState } from '@/shell/sdk';
import { editDescription, taskQuery } from '../api';
import type { DescriptionConflict as Conflict, Task } from '../types';
import { DescriptionConflict } from './DescriptionConflict';
import { DescriptionEditorWarmup } from './DescriptionEditorWarmup';
import { MoreButton } from './MoreButton';
import { TaskLoading } from './TaskLoading';

// Stable, so that a chip keeps the focus when the description renders again.
const renderRef = (ref: string, label?: string) => <EntityChip refId={ref} title={label} />;
const renderMention = (handle: string) => (
  <span className="rounded-sm bg-sunken px-1 text-fg-2">@{handle}</span>
);

/**
 * A description taller than this is cut in read mode (px), so the agent box and the sub-tasks stay
 * near the top. A text only a little taller is shown whole: cutting it would save nothing.
 */
const CUT = 224;
const SLACK = 64;

/** Whether the read view is taller than the cut; measured again when its size changes. */
function useLong(content: RefObject<HTMLElement | null>, reading: boolean): boolean {
  const [long, setLong] = useState(false);
  useLayoutEffect(() => {
    const element = content.current;
    if (!reading || !element) return;
    const measure = () => {
      setLong(element.offsetHeight > CUT + SLACK);
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => {
      observer.disconnect();
    };
  }, [content, reading]);
  return long;
}

interface Draft {
  markdown: string;
  baseRev: number;
}
function descriptionConflict(value: unknown): value is Conflict {
  if (typeof value !== 'object' || value === null) return false;
  const candidate = value as Partial<Conflict>;
  return (
    typeof candidate.theirs === 'string' &&
    typeof candidate.mine === 'string' &&
    typeof candidate.current?.description_rev === 'number'
  );
}

export function TaskDescription({ task }: { task: Task }) {
  const [draft, setDraft] = useState<Draft | null>(null);
  const latestDraft = useRef<Draft | null>(null);
  const editor = useRef<HTMLDivElement>(null);
  // Marks this editor's own toolbar, menus and pickers, so another editor does not count as inside.
  const surfaceId = `task-description-${useId()}`;
  const changeDraft = (next: Draft | null) => {
    latestDraft.current = next;
    setDraft(next);
  };
  const [conflict, setConflict] = useState<Conflict | null>(null);
  const [failure, setFailure] = useState('');
  const [saved, setSaved] = useState<Task | null>(null);
  const read = useRef<HTMLButtonElement>(null);
  const suppressFocus = useRef(false);
  const inFlight = useRef(false);
  const client = useQueryClient();
  const write = useWriteState();
  const peek = usePeek();
  const navigate = useNavigate();
  const shown = saved && saved.description_rev > task.description_rev ? saved : task;
  const content = useRef<HTMLDivElement>(null);
  const [all, setAll] = useState(false);
  const long = useLong(content, draft === null);
  const cut = long && !all;
  const services: EditorHostServices = {
    searchRefs: () => Promise.resolve([]),
    searchPeople,
    renderChip: (ref) => <EntityChip refId={ref} />,
    openRef: (ref, mode) => {
      if (mode === 'peek') void peek.open(ref);
      else void navigate({ to: `/r/${ref}` });
    },
  };
  const mutation = useMutation({
    mutationFn: ({ markdown, baseRev, key }: Draft & { key: string }) =>
      editDescription(task.key, { base_rev: baseRev, markdown }, key),
  });
  // Focus returns to the read view after Escape, Mod-Enter or a button, never after an outside
  // click or Tab: the person already moved on, and pulling focus back would steal it.
  const stop = (restoreFocus = true) => {
    changeDraft(null);
    setConflict(null);
    setFailure('');
    if (!restoreFocus) return;
    suppressFocus.current = true;
    requestAnimationFrame(() => {
      read.current?.focus();
      suppressFocus.current = false;
    });
  };
  const save = async (next: Draft, restoreFocus = true) => {
    if (write.disabled || inFlight.current) return;
    inFlight.current = true;
    setFailure('');
    try {
      const response = await mutation.mutateAsync({ ...next, key: newIdempotencyKey() });
      setSaved(response);
      stop(restoreFocus);
    } catch (error) {
      const api = toApiError(error);
      if (api.status === 412 && descriptionConflict(api.problem)) {
        setConflict(api.problem);
      } else if (api.status === 412) {
        setFailure('The task changed. Review and save again');
        try {
          const current = await client.query({ ...taskQuery(task.key), staleTime: 0 });
          changeDraft({ markdown: next.markdown, baseRev: current.description_rev });
        } catch {
          /* The draft remains available for retry. */
        }
      } else setFailure(api.problem?.detail ?? api.message);
    } finally {
      inFlight.current = false;
    }
  };
  // Focus left this editing surface (this editor, its selection toolbar, link field, slash menu
  // and pickers count as inside; another editor, such as the comment composer, does not): save what was typed, or just close when unchanged.
  const leave = (event: FocusEvent<HTMLElement>) => {
    const next = event.relatedTarget;
    if (
      next instanceof Node &&
      (event.currentTarget.contains(next) || isInsideEditorSurface(next, surfaceId))
    )
      return;
    if (conflict || inFlight.current) return;
    // The editor flushes its debounced change on blur, which runs before this handler; the
    // microtask also lets a batched onChange state update land in the ref.
    queueMicrotask(() => {
      const latest = latestDraft.current;
      if (!latest || inFlight.current) return;
      const unchanged = latest.markdown === shown.description_md;
      if (unchanged && latest.baseRev === shown.description_rev) stop(false);
      else void save(latest, false);
    });
  };
  const start = (explicit = false) => {
    if (!write.disabled && (explicit || !suppressFocus.current)) {
      setFailure('');
      // Editing shows the whole text, and so does the read view after it.
      setAll(true);
      changeDraft({ markdown: shown.description_md, baseRev: shown.description_rev });
    }
  };
  return (
    <section id="description" aria-labelledby="task-description-heading" className="space-y-3">
      <DescriptionEditorWarmup services={services} />
      <h2 id="task-description-heading" className="sr-only">
        Description
      </h2>
      {draft ? (
        <div
          ref={editor}
          onBlur={leave}
          onKeyDownCapture={(e) => {
            // Only the conflict view has no editor of its own to report Escape.
            if (conflict && e.key === 'Escape') {
              e.preventDefault();
              e.stopPropagation();
              if (!inFlight.current) stop();
            }
          }}
          className="space-y-3"
        >
          {conflict ? (
            <DescriptionConflict
              key={`${String(conflict.current.description_rev)}:${conflict.mine}`}
              conflict={conflict}
              disabled={write.disabled || mutation.isPending}
              onSave={(markdown) => {
                void save({ markdown, baseRev: conflict.current.description_rev });
              }}
              onTakeTheirs={() => {
                setSaved(conflict.current);
                stop();
              }}
            />
          ) : (
            <>
              <Suspense
                fallback={<TaskLoading label="Loading description editor" className="h-40" />}
              >
                <RichTextEditor
                  preset="description"
                  chrome="floating"
                  surfaceId={surfaceId}
                  value={draft.markdown}
                  services={services}
                  // eslint-disable-next-line jsx-a11y/no-autofocus -- Focus follows the explicit edit action.
                  autoFocus
                  ariaLabel="Description"
                  readOnly={write.disabled || mutation.isPending}
                  onChange={(markdown) => {
                    if (latestDraft.current) changeDraft({ ...latestDraft.current, markdown });
                  }}
                  onSubmit={(markdown) => {
                    void save({ ...draft, markdown });
                  }}
                  onEscape={() => {
                    if (!inFlight.current) stop();
                  }}
                />
              </Suspense>
              {shown.description_rev !== draft.baseRev && (
                <div role="status" className="space-y-2 text-sm text-fg-2">
                  <p>The description changed while you were editing.</p>
                  <Button
                    size="sm"
                    onClick={() => {
                      changeDraft({
                        markdown: shown.description_md,
                        baseRev: shown.description_rev,
                      });
                    }}
                  >
                    Use new description
                  </Button>
                </div>
              )}
              {(failure || shown.description_rev !== draft.baseRev) && (
                <div className="flex gap-2">
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={write.disabled || mutation.isPending}
                    onClick={() => {
                      // Blur flushes the editor's 150 ms debounce before reading the draft. The
                      // ref also covers a blur and click batched before React updates state.
                      const active = document.activeElement;
                      if (active instanceof HTMLElement && editor.current?.contains(active))
                        active.blur();
                      if (latestDraft.current) void save(latestDraft.current);
                    }}
                  >
                    Save description
                  </Button>
                  <Button
                    size="sm"
                    disabled={mutation.isPending}
                    onClick={() => {
                      stop();
                    }}
                  >
                    Cancel
                  </Button>
                </div>
              )}
            </>
          )}
          {failure && (
            <p role="alert" className="text-sm text-bad-ink">
              {failure}
            </p>
          )}
        </div>
      ) : (
        <div className="flex flex-col gap-1">
          <div className="relative -mx-1.5 min-h-7 rounded-md px-1.5 py-0.5 hover:bg-hover">
            <Button
              ref={read}
              aria-label="Edit description"
              variant="ghost"
              disabled={write.disabled}
              className="absolute inset-0 h-full w-full cursor-text"
              onFocus={() => {
                start();
              }}
              onClick={() => {
                start(true);
              }}
            />
            <div
              data-cut={cut ? '' : undefined}
              className={cn(
                'pointer-events-none relative text-[13.5px] leading-5.5 [&_a]:pointer-events-auto [&_button]:pointer-events-auto',
                cut &&
                  'max-h-56 overflow-hidden mask-[linear-gradient(#000_calc(100%-64px),transparent)]',
              )}
              // Keyboard focus and find-in-page reach the hidden part by scrolling it into view.
              onFocusCapture={(event) => {
                const { top } = event.currentTarget.getBoundingClientRect();
                const { bottom } = event.target.getBoundingClientRect();
                if (cut && bottom - top + event.currentTarget.scrollTop > CUT - SLACK) setAll(true);
              }}
              onScroll={(event) => {
                if (!cut || event.currentTarget.scrollTop === 0) return;
                event.currentTarget.scrollTop = 0;
                setAll(true);
              }}
            >
              <div ref={content} className="flow-root [&>*:first-child>*:first-child]:mt-0">
                {shown.description_md ? (
                  <Markdown
                    markdown={shown.description_md}
                    renderRef={renderRef}
                    renderMention={renderMention}
                  />
                ) : (
                  <p className="text-fg-3">Add a description…</p>
                )}
              </div>
            </div>
          </div>
          {long && (
            <MoreButton
              expanded={all}
              onClick={() => {
                setAll(!all);
              }}
            >
              {all ? 'Show less' : 'Show full description'}
            </MoreButton>
          )}
        </div>
      )}
    </section>
  );
}
