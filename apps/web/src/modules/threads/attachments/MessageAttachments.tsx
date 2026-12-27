import { Icon } from '@wrapt/ui';
import { Paperclip } from 'lucide-react';

export interface MessageAttachment {
  name: string;
  file_id?: string | undefined;
}

const tag =
  'inline-flex h-5.5 max-w-80 items-center gap-1 rounded-md bg-sunken px-1.5 text-xs text-fg-2 ring-1 ring-inset ring-line';

/** A user message's `.th-u-att` row: a file with an id opens its content; a reference is plain text. */
export function MessageAttachments({ attachments }: { attachments: readonly MessageAttachment[] }) {
  if (attachments.length === 0) return null;
  return (
    <ul aria-label="Attachments" className="mt-1.5 flex flex-wrap gap-1.25">
      {attachments.map((a, index) => (
        <li key={`${a.file_id ?? a.name}-${String(index)}`}>
          {a.file_id ? (
            <a
              href={`/api/v1/files/${a.file_id}/content`}
              target="_blank"
              rel="noopener"
              className={`${tag} hover:text-fg`}
            >
              <Icon icon={Paperclip} size={12} className="flex-none" />
              <span className="truncate">{a.name}</span>
            </a>
          ) : (
            <span className={tag}>
              <Icon icon={Paperclip} size={12} className="flex-none" />
              <span className="truncate">{a.name}</span>
            </span>
          )}
        </li>
      ))}
    </ul>
  );
}
