import { Icon, Spinner } from '@wrapt/ui';
import { Paperclip, RotateCw, X } from 'lucide-react';
import { useId } from 'react';
import { formatFileSize } from './upload';
import type { AttachmentItem } from './use-attachments';

/**
 * The composer's `.nc-tags` row of attached files; nothing for an empty list. Without `onRemove`
 * the chips cannot be removed (the message that carries them is on its way).
 */
export function AttachmentChips({
  items,
  onRemove,
  onRetry,
}: {
  items: readonly AttachmentItem[];
  onRemove?: ((id: string) => void) | undefined;
  onRetry?: ((id: string) => void) | undefined;
}) {
  if (items.length === 0) return null;
  return (
    <ul aria-label="Attached files" className="flex flex-wrap gap-1.5 px-3 pt-2.5">
      {items.map((item) => (
        <Chip key={item.id} item={item} onRemove={onRemove} onRetry={onRetry} />
      ))}
    </ul>
  );
}

function Chip({
  item,
  onRemove,
  onRetry,
}: {
  item: AttachmentItem;
  onRemove?: ((id: string) => void) | undefined;
  onRetry?: ((id: string) => void) | undefined;
}) {
  const errorId = useId();
  const failed = item.status === 'failed';
  return (
    <li
      title={failed ? item.error : item.name}
      aria-describedby={failed ? errorId : undefined}
      data-status={item.status}
      className={`inline-flex h-6 max-w-80 items-center gap-1.25 rounded-md bg-sunken py-0 pr-1 pl-2 text-xs ring-1 ring-inset ${
        failed ? 'text-bad-ink ring-bad' : 'text-fg-2 ring-line'
      }`}
    >
      <Icon icon={Paperclip} size={13} className="flex-none" />
      <span className="truncate text-fg">{item.name}</span>
      <span className="flex-none whitespace-nowrap">{formatFileSize(item.size)}</span>
      {item.status === 'uploading' ? <Spinner label={`Uploading ${item.name}`} /> : null}
      {failed ? (
        <span id={errorId} className="sr-only">
          {item.error ?? 'The upload failed.'}
        </span>
      ) : null}
      {failed && onRetry ? (
        <button
          type="button"
          aria-label={`Retry ${item.name}`}
          onClick={() => {
            onRetry(item.id);
          }}
          className="grid size-4.5 place-items-center rounded-sm text-fg-3 hover:bg-hover hover:text-fg"
        >
          <Icon icon={RotateCw} size={12} />
        </button>
      ) : null}
      {onRemove ? (
        <button
          type="button"
          aria-label={`Remove ${item.name}`}
          onClick={() => {
            onRemove(item.id);
          }}
          className="grid size-4.5 place-items-center rounded-sm text-fg-3 hover:bg-hover hover:text-fg"
        >
          <Icon icon={X} size={12} />
        </button>
      ) : null}
    </li>
  );
}
