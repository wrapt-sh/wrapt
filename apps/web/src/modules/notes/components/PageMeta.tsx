import { Button, Icon } from '@wrapt/ui';
import { ArrowRight, Paperclip, X } from 'lucide-react';
import { lazy, Suspense, useState } from 'react';
import { useAttachments } from '../attachments';
import { useBacklinks } from '../backlinks';
import type { Note } from '../types';
import { RefChip } from './RefChip';

// The ref search loads when "Attach to…" is first used (WK2b D14).
const AttachPicker = lazy(() => import('./AttachPicker'));

/**
 * The quiet line under the title (mockup `.page-meta`, UI5 B2): "Attached to" chips with a detach
 * cross on hover, and "N backlinks" that opens the chips of the pages and items that link here.
 * Nothing renders when the page has neither (and no attach picker is open). It replaces the
 * Properties table and the "Linked from" footer; the attach logic is the old Properties' (NTS-FR-70).
 */
export function PageMeta({
  note,
  writable,
  picking,
  onPickingChange,
}: {
  note: Note;
  writable: boolean;
  picking: boolean;
  onPickingChange: (picking: boolean) => void;
}) {
  const attachments = useAttachments(note.key);
  const backlinks = useBacklinks(note.key);
  const [expanded, setExpanded] = useState(false);
  const attachedRefs = note.attached.map((a) => a.ref);
  const showPicker = picking && writable;
  if (note.attached.length === 0 && backlinks.length === 0 && !showPicker) return null;
  return (
    <>
      <div
        role="group"
        aria-label="Page meta"
        className="mt-1 mb-0.5 flex flex-wrap items-center gap-x-4 gap-y-1.5 text-[13px] text-fg-3"
      >
        {(note.attached.length > 0 || showPicker) && (
          <span className="inline-flex flex-wrap items-center gap-[5px]">
            <Icon icon={Paperclip} size={14} />
            <span>Attached to</span>
            {note.attached.map((a) => (
              <span key={a.ref} className="group/chip inline-flex max-w-full items-center">
                <RefChip quiet refId={a.ref} title={a.title ?? undefined} />
                {writable && (
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    aria-label={`Detach ${a.ref}`}
                    disabled={attachments.pending}
                    className="size-5 min-w-0 text-fg-3 opacity-0 [@media(hover:none)]:opacity-100 group-focus-within/chip:opacity-100 group-hover/chip:opacity-100"
                    onClick={() => {
                      attachments.detach(a.ref);
                    }}
                  >
                    <Icon icon={X} size={12} />
                  </Button>
                )}
              </span>
            ))}
          </span>
        )}
        {backlinks.length > 0 && (
          <button
            type="button"
            aria-expanded={expanded}
            className="-ml-1.5 inline-flex items-center gap-[5px] rounded-md px-1.5 py-0.5 hover:bg-hover hover:text-fg-2"
            onClick={() => {
              setExpanded((open) => !open);
            }}
          >
            <Icon icon={ArrowRight} size={14} />
            {`${String(backlinks.length)} ${backlinks.length > 1 ? 'backlinks' : 'backlink'}`}
          </button>
        )}
      </div>
      {showPicker && (
        <div className="mt-1.5 w-full max-w-md">
          <Suspense fallback={<span className="text-sm text-fg-2">Loading…</span>}>
            <AttachPicker
              exclude={[...attachedRefs, note.key]}
              onPick={(ref) => {
                attachments.attach(ref);
                onPickingChange(false);
              }}
              onClose={() => {
                onPickingChange(false);
              }}
            />
          </Suspense>
        </div>
      )}
      {expanded && backlinks.length > 0 && (
        <ul aria-label="Backlinks" className="flex flex-wrap gap-[5px] pt-2 pb-0.5">
          {backlinks.map((item) => (
            <li key={item.link_id}>
              <RefChip
                quiet
                refId={item.other.ref}
                title={item.other.title}
                state={
                  item.other.state === 'active' || item.other.state === 'archived'
                    ? item.other.state
                    : 'deleted'
                }
              />
            </li>
          ))}
        </ul>
      )}
    </>
  );
}
