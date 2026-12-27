import { ApiError, newIdempotencyKey } from '@wrapt/api-client/query';
import { RichTextEditor } from '@wrapt/editor';
import { Button, Icon } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { ArrowUp, Paperclip } from 'lucide-react';
import { Suspense, useEffect, useId, useMemo, useRef, useState } from 'react';
import { getDataLayer } from '@/data/current';
import { notify } from '@/data/notify';
import { guardedMutationFn, useWriteState } from '@/data/write-guard';
// Router context, not `@/shell/services`: that module imports the registry, which imports the SDK
// that lazily loads this file (a dependency cycle).
import { useRouter } from '@tanstack/react-router';
import { useEditorServices } from '../editor/services';
import { PersonAvatar } from '../people/PersonAvatar';
import {
  createComment,
  editComment,
  invalidateComments,
  isCommentsKey,
  type Page_CommentDto,
  type CommentAnchor,
  type CommentDto,
} from './api';
import { anchorKey } from './threads';
import { createCommentDrafts } from './drafts';
import { MarkdownText } from './MarkdownText';

interface Props {
  subject: string;
  parentId?: string;
  comment?: CommentDto;
  rows: readonly CommentDto[];
  onCancel?: () => void;
  onDone?: () => void;
  onCreated?: (id: string) => void;
  /** Text for an empty composer (a stored draft wins), such as a quoted selection. */
  initialDraft?: string;
  /** Open the editor at once, focused, instead of the inactive preview. */
  autoFocus?: boolean;
  /**
   * The page placement (Notes, mockup `.page-comments .pc-new`): the author's avatar, the editor
   * and a "Comment" button on one row, and no visible label or hint.
   */
  inline?: boolean;
  /** A new thread's anchor (an item `{ item }` or a point); ignored for replies and edits. */
  anchor?: CommentAnchor;
  /**
   * The compact look (a Linear-style card: "Leave a comment…" with the attach and send icon buttons
   * at the bottom right). Behaviour is the same as the default look; a reply or an edit keeps its
   * buttons, so use it for the new-comment composer.
   */
  compact?: boolean;
  /** `compact` only: files picked with the attach button. Without it there is no attach button. */
  onAttach?: (files: File[]) => void;
}
interface Submit {
  text: string;
  key: string;
  generation: number;
  baseComment?: Pick<CommentDto, 'id' | 'version'>;
}
interface Sending extends Submit {
  id?: string;
}
type Normalize = (markdown: string) => string;

/** D2 and D23: drafts and the pending entry belong to this composer, never the query cache. */
export function CommentBox({
  subject,
  parentId,
  comment,
  rows,
  onCancel,
  onDone,
  onCreated,
  initialDraft,
  autoFocus: openFocused = false,
  inline = false,
  anchor,
  compact = false,
  onAttach,
}: Props) {
  const { api, user, platform } = useRouter().options.context.shell,
    layer = getDataLayer();
  const writeState = useWriteState(),
    id = useId(),
    input = useRef<HTMLDivElement>(null);
  const services = useEditorServices();
  const cancellable = onCancel !== undefined;
  const card = compact && !inline;
  const attachInput = useRef<HTMLInputElement>(null);
  const hint = card ? 'Leave a comment…' : 'Write a comment… Use [[ to link, @ to mention';
  const label = comment ? 'Edit comment' : parentId ? 'Reply' : 'Comment';
  const draftKey = comment
    ? `edit:${comment.id}`
    : parentId
      ? `reply:${subject}:${parentId}`
      : anchor !== undefined
        ? `new:${subject}:${anchorKey(anchor)}`
        : `new:${subject}`;
  const drafts = useMemo(() => createCommentDrafts(user), [user]);
  const [baseComment] = useState(() =>
    comment ? { id: comment.id, version: comment.version } : undefined,
  );
  const [original] = useState(comment?.body_md ?? '');
  const [value, setValue] = useState(
    () => drafts.read(draftKey) || original || (initialDraft ?? ''),
  );
  const latestMarkdown = useRef(value);
  const modified = useRef(false);
  const discarded = useRef(false);
  const finalised = useRef(false);
  const [active, setActive] = useState(Boolean(comment || parentId || cancellable || openFocused));
  const [editorEpoch, setEditorEpoch] = useState(0);
  const retiredEditorEpoch = useRef(-1);
  const [autoFocus, setAutoFocus] = useState(true);
  const focusAfterSubmit = useRef(false);
  const [normalize, setNormalize] = useState<Normalize | null>(null);
  const [unflushedInput, setUnflushedInput] = useState(false);
  const [sending, setSending] = useState<Sending | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [contentError, setContentError] = useState(false);
  const alive = useRef(true);

  useEffect(() => {
    const movedOutside = (event: Event) => {
      if (event.target instanceof Node && !input.current?.closest('form')?.contains(event.target))
        focusAfterSubmit.current = false;
    };
    document.addEventListener('focusin', movedOutside);
    document.addEventListener('pointerdown', movedOutside);
    return () => {
      document.removeEventListener('focusin', movedOutside);
      document.removeEventListener('pointerdown', movedOutside);
    };
  }, []);

  useEffect(
    () =>
      layer.onAccessChange(() => {
        setEditorEpoch((epoch) => epoch + 1);
      }),
    [layer],
  );

  const editingId = comment?.id;
  // Importing the Markdown entry statically would pull the parser into the reading path.
  useEffect(() => {
    if (!active || !editingId) return;
    let current = true;
    void import('@wrapt/editor/markdown').then(({ normalizeMarkdown }) => {
      if (current) setNormalize(() => normalizeMarkdown);
    });
    return () => {
      current = false;
    };
  }, [active, editingId]);

  const changeValue = (text: string) => {
    if (discarded.current || finalised.current) return;
    latestMarkdown.current = text;
    modified.current = true;
    if (alive.current) {
      setValue(text);
      setUnflushedInput(false);
      drafts.schedule(draftKey, text);
    } else {
      // The editor flushes on unmount, after the host's cleanup. Preserve that last keystroke.
      drafts.write(draftKey, text);
    }
  };
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
      drafts.cancel(draftKey);
      if (modified.current && !discarded.current && !finalised.current)
        drafts.write(draftKey, latestMarkdown.current);
    };
  }, [drafts, draftKey]);

  useEffect(() => {
    if (!sending) return;
    const check = () => {
      if (sending.generation !== layer.generation.current()) {
        drafts.cancel(draftKey);
        setSending(null);
        latestMarkdown.current = '';
        modified.current = false;
        setValue('');
        setError(null);
      }
    };
    const off = layer.queryClient.getQueryCache().subscribe(check);
    // Generation has no observable interface. Cache events cover normal quarantines; this
    // short-lived monitor also clears a held create after a bare authorization advance.
    const timer = setInterval(check, 16);
    return () => {
      off();
      clearInterval(timer);
    };
  }, [layer, sending, drafts, draftKey]);
  const reported = useRef<string | null>(null);
  const delivered = sending?.id !== undefined && rows.some((row) => row.id === sending.id);
  useEffect(() => {
    const id = sending?.id;
    if (!id) return;
    let active = true;
    const check = () => {
      if (!active || reported.current === id) return;
      const found = layer.queryClient
        .getQueryCache()
        .findAll()
        .some((query) => {
          if (!isCommentsKey(query.queryKey, subject)) return false;
          return (query.state.data as Page_CommentDto | undefined)?.items.some(
            (row) => row.id === id,
          );
        });
      if (found) {
        // Several queued checks (the first one plus cache events) can find the row before
        // setSending(null) re-renders and runs this effect's cleanup: report it once.
        reported.current = id;
        setSending(null);
        onCreated?.(id);
        onDone?.();
      }
    };
    // A name query may be created while a newly delivered comment renders. Schedule the check
    // outside that render before updating this composer's pending state.
    const off = layer.queryClient.getQueryCache().subscribe(() => {
      queueMicrotask(check);
    });
    queueMicrotask(check);
    return () => {
      active = false;
      off();
    };
  }, [layer, onDone, onCreated, sending, subject]);

  // The draft each in-flight submit started from, by idempotency key. A response that arrives
  // after the composer was reopened must not delete or overwrite a newer draft under the same key.
  const submittedFrom = useRef(new Map<string, string>());
  const ownsDraft = (vars: Submit) => {
    const stored = drafts.read(draftKey);
    return stored === '' || stored === vars.text || stored === submittedFrom.current.get(vars.key);
  };
  const mutation = useMutation<CommentDto, Error, Submit>({
    mutationFn: guardedMutationFn(async (vars: Submit) => {
      if (vars.generation !== layer.generation.current())
        throw new ApiError({ kind: 'forbidden', status: 403, message: 'Access changed' });
      if (vars.baseComment)
        return editComment(api, vars.baseComment, { body_md: vars.text }, vars.key);
      return createComment(
        api,
        {
          subject,
          body_md: vars.text,
          ...(parentId ? { parent_id: parentId } : {}),
          ...(anchor !== undefined && !parentId ? { anchor } : {}),
        },
        vars.key,
      );
    }),
    onSuccess: async (saved, vars) => {
      if (vars.generation !== layer.generation.current()) return;
      // Final editor flushes can arrive after onDone unmounts an edit or reply.
      finalised.current = true;
      modified.current = false;
      if (alive.current && !comment) setSending({ ...vars, id: saved.id });
      // The comment is saved even when the composer left the screen meanwhile: drop its draft and
      // refresh the stream.
      if (ownsDraft(vars)) drafts.remove(draftKey);
      submittedFrom.current.delete(vars.key);
      await invalidateComments(subject);
      if (alive.current && comment && vars.generation === layer.generation.current()) onDone?.();
    },
    onError: (failure, vars) => {
      if (vars.generation !== layer.generation.current()) return;
      if (alive.current) setSending(null);
      const owns = ownsDraft(vars);
      submittedFrom.current.delete(vars.key);
      if (owns) changeValue(vars.text);
      const message =
        comment && failure instanceof ApiError && failure.status === 412
          ? 'This comment changed. Reload it.'
          : comment
            ? 'Could not save comment'
            : 'Could not post comment';
      if (alive.current) setError(message);
      notify({ title: message });
      if (failure instanceof ApiError && failure.status === 412) void invalidateComments(subject);
    },
  });

  const unchanged = (text: string) =>
    Boolean(comment && (!normalize || normalize(text) === normalize(original)));
  const readOnly = writeState.disabled || mutation.isPending || Boolean(sending);
  useEffect(() => {
    const group = input.current;
    if (!group || readOnly || !focusAfterSubmit.current) return;
    const restore = () => {
      if (!focusAfterSubmit.current) return;
      const focused = document.activeElement;
      if (focused !== document.body && !group.closest('form')?.contains(focused)) {
        focusAfterSubmit.current = false;
        return;
      }
      const editable = group.querySelector<HTMLElement>(
        '[contenteditable="true"], textarea:not([readonly])',
      );
      if (!editable) return;
      focusAfterSubmit.current = false;
      editable.focus({ preventScroll: true });
    };
    // The lazy editor can mount or apply readOnly after the host's send has settled.
    const observer = new MutationObserver(restore);
    observer.observe(group, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ['contenteditable', 'readonly'],
    });
    restore();
    return () => {
      observer.disconnect();
    };
  }, [active, editorEpoch, readOnly]);

  const submit = (
    text = latestMarkdown.current,
    hadFocus = input.current?.closest('form')?.contains(document.activeElement) ?? false,
  ) => {
    if (
      writeState.disabled ||
      mutation.isPending ||
      sending ||
      contentError ||
      !text.trim() ||
      unchanged(text)
    )
      return;
    focusAfterSubmit.current = hadFocus;
    const vars: Submit = {
      text,
      key: newIdempotencyKey(),
      generation: layer.generation.current(),
      ...(baseComment ? { baseComment } : {}),
    };
    submittedFrom.current.set(vars.key, drafts.read(draftKey));
    drafts.cancel(draftKey);
    setError(null);
    if (!comment) {
      // Post-submit focus belongs to the host: a remounted read-only editor must not steal it
      // later if the user moves to another control while the request is in flight.
      setAutoFocus(false);
      setSending(vars);
      // Reset the document even when onChange and this clear share a React batch. Ignore the
      // submitted instance's final flush, but keep draft flushes from access-change remounts.
      retiredEditorEpoch.current = editorEpoch;
      setEditorEpoch((epoch) => epoch + 1);
      latestMarkdown.current = '';
      modified.current = false;
      setValue('');
      setUnflushedInput(false);
    }
    mutation.mutate(vars);
  };
  const submitLatest = () => {
    // Blur finalises a trailing typed mention and flushes the editor's 150 ms debounce.
    // Read the ref afterwards, including when blur and submit share a React batch.
    const focused = document.activeElement;
    const hadFocus = input.current?.closest('form')?.contains(focused) ?? false;
    if (focused instanceof HTMLElement && input.current?.contains(focused)) focused.blur();
    submit(latestMarkdown.current, hadFocus);
  };
  const cancel = () => {
    discarded.current = true;
    drafts.remove(draftKey);
    onCancel?.();
  };

  return (
    <div className="space-y-3">
      {sending && !delivered && sending.generation === layer.generation.current() && (
        <article
          aria-label="Sending comment"
          className="rounded-md border border-line bg-surface p-3"
        >
          <p className="mb-2 text-sm text-fg-2">Sending…</p>
          <MarkdownText markdown={sending.text} />
        </article>
      )}
      <form
        className={
          inline
            ? 'flex items-center gap-2.5'
            : card
              ? 'flex flex-col gap-1 rounded-lg bg-surface px-3 pt-2.5 pb-2 shadow-md'
              : 'space-y-2'
        }
        onBlur={
          inline && onCancel
            ? (event) => {
                // Mockup `.pc-new`: leaving an empty composer closes it.
                const next = event.relatedTarget;
                if (next instanceof Node && event.currentTarget.contains(next)) return;
                if (sending || mutation.isPending || latestMarkdown.current.trim() !== '') return;
                cancel();
              }
            : undefined
        }
        onSubmit={(event) => {
          event.preventDefault();
          submitLatest();
        }}
      >
        {inline && <PersonAvatar userId={user.id} className="size-[22px] self-start" />}
        <div
          className={
            inline || card
              ? `min-w-0 ${card ? 'min-h-14' : 'flex-1'} space-y-1 [&_.wrapt-editor]:border-0! [&_.wrapt-editor]:bg-transparent! [&_.wrapt-editor]:shadow-none! [&_.wrapt-editor:focus-within]:shadow-none! [&_.wrapt-prose]:min-h-0! [&_.wrapt-prose]:px-0! [&_.wrapt-prose]:py-1! [&_.wrapt-prose]:outline-none! [&_.wrapt-editor]:text-[14px]! [&_.wrapt-toolbar]:hidden!`
              : 'contents'
          }
        >
          <p id={`${id}-label`} className={inline ? 'sr-only' : 'text-sm font-medium text-fg-2'}>
            {label}
          </p>
          {active ? (
            <div
              ref={input}
              role="group"
              aria-label={label}
              aria-describedby={writeState.label ? `${id}-write-state` : undefined}
              onInputCapture={() => {
                // A mounted new-comment composer can start another unsent draft after delivery.
                if (!mutation.isPending && !sending) finalised.current = false;
                setUnflushedInput(true);
              }}
            >
              <Suspense
                fallback={
                  <div
                    role="status"
                    aria-label="Loading comment editor"
                    className="h-22 animate-pulse rounded-sm bg-hover motion-reduce:animate-none"
                  />
                }
              >
                <RichTextEditor
                  key={editorEpoch}
                  preset="comment"
                  value={value}
                  services={services}
                  // eslint-disable-next-line jsx-a11y/no-autofocus -- Focus follows composer activation.
                  autoFocus={autoFocus}
                  ariaLabel={label}
                  placeholder={inline ? 'Add a comment…' : hint}
                  readOnly={readOnly}
                  onChange={(text) => {
                    if (editorEpoch > retiredEditorEpoch.current) changeValue(text);
                  }}
                  onSubmit={(text) => {
                    if (editorEpoch > retiredEditorEpoch.current) submit(text);
                  }}
                  {...(onCancel && !mutation.isPending
                    ? {
                        onEscape: () => {
                          if (editorEpoch > retiredEditorEpoch.current) cancel();
                        },
                      }
                    : {})}
                  onContentError={() => {
                    if (editorEpoch > retiredEditorEpoch.current) setContentError(true);
                  }}
                />
              </Suspense>
            </div>
          ) : (
            <button
              type="button"
              aria-labelledby={`${id}-label ${id}-preview`}
              aria-describedby={writeState.label ? `${id}-write-state` : undefined}
              className={
                card
                  ? 'min-h-14 w-full whitespace-pre-wrap rounded-sm px-0 py-1 text-left text-[14px] text-fg outline-none focus-visible:[box-shadow:var(--ring-focus)] disabled:opacity-50'
                  : 'min-h-22 w-full whitespace-pre-wrap rounded-sm border border-line-control bg-surface px-2.25 py-1.5 text-left text-md text-fg outline-none hover:border-fg-3 focus:border-accent focus:[box-shadow:var(--ring-focus)] disabled:opacity-50'
              }
              disabled={writeState.disabled}
              onFocus={() => {
                setActive(true);
              }}
              onClick={() => {
                setActive(true);
              }}
            >
              {value ? (
                <span id={`${id}-preview`} className="line-clamp-3">
                  {value.split('\n').slice(0, 3).join('\n')}
                </span>
              ) : (
                <span id={`${id}-preview`} className="text-fg-3">
                  {hint}
                </span>
              )}
            </button>
          )}
          {error && (
            <p role="alert" className="text-sm text-bad-ink">
              {error}
            </p>
          )}
          {writeState.label && (
            <p id={`${id}-write-state`} className="text-sm text-fg-2">
              {writeState.label}
            </p>
          )}
        </div>
        {card ? (
          <div className="flex items-center justify-end gap-1">
            {onAttach !== undefined && (
              <>
                <input
                  ref={attachInput}
                  type="file"
                  multiple
                  hidden
                  tabIndex={-1}
                  aria-label="Choose files to attach"
                  onChange={(event) => {
                    const el = event.currentTarget;
                    const files = Array.from(el.files ?? []);
                    el.value = '';
                    if (files.length > 0) onAttach(files);
                  }}
                />
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  aria-label="Attach file"
                  title="Attach file"
                  disabled={writeState.disabled}
                  onClick={() => {
                    attachInput.current?.click();
                  }}
                >
                  <Icon icon={Paperclip} />
                </Button>
              </>
            )}
            <Button
              type="submit"
              variant="ghost"
              size="icon-sm"
              aria-label="Submit"
              title="Submit"
              aria-keyshortcuts="Meta+Enter Control+Enter"
              disabled={
                writeState.disabled ||
                mutation.isPending ||
                Boolean(sending) ||
                contentError ||
                !active ||
                (!unflushedInput && (!value.trim() || unchanged(value)))
              }
            >
              <Icon icon={ArrowUp} />
            </Button>
          </div>
        ) : (
          <div className="flex items-center gap-2">
            <Button
              type="submit"
              variant="primary"
              size="sm"
              aria-keyshortcuts="Meta+Enter Control+Enter"
              disabled={
                writeState.disabled ||
                mutation.isPending ||
                Boolean(sending) ||
                contentError ||
                !active ||
                (!unflushedInput && (!value.trim() || unchanged(value)))
              }
            >
              {inline ? 'Comment' : 'Submit'}
            </Button>
            {onCancel && !inline && (
              <Button type="button" size="sm" onClick={cancel} disabled={mutation.isPending}>
                Cancel
              </Button>
            )}
            {!inline && (
              <span className="ml-auto text-xs text-fg-3">
                {platform === 'mac' ? '⌘' : 'Ctrl+'}Enter to submit
              </span>
            )}
          </div>
        )}
      </form>
    </div>
  );
}
