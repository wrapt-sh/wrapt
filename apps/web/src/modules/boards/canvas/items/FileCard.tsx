import { formatFileSize } from '@wrapt/board-engine';
import { Icon } from '@wrapt/ui';
import { Download, FileText } from 'lucide-react';
import { stringData } from '../item-style';
import { boardFileUrl } from './Image';
import { ItemBox, type ItemViewProps } from './Item';

/**
 * The kind of a media type as people read it: `application/pdf` is `PDF`, `image/svg+xml` `SVG`,
 * `application/vnd.ms-excel` `EXCEL`; `FILE` when there is no type or it says nothing
 * (`application/octet-stream`).
 */
export function fileKindLabel(mime: string): string {
  const subtype = mime.split('/')[1];
  if (subtype === undefined || subtype === '' || subtype === 'octet-stream') return 'FILE';
  const base = subtype.split(/[+;]/)[0] ?? subtype;
  const last = base.split('.').pop() ?? base;
  const word = last.split('-').pop() ?? last;
  return (word === '' ? 'FILE' : word).toUpperCase().slice(0, 8);
}

/**
 * A file card (mockup `.bi-file`): the name, the kind and size, and a download link. The file is
 * in the files service (`d.file`), and the browser loads it only through
 * `/api/v1/files/{id}/content`, which checks the person's access to the board.
 */
export function FileCard(view: ItemViewProps) {
  const { item } = view;
  const file = stringData(item, 'file');
  const name = stringData(item, 'name') || item.text || 'File';
  const size = formatFileSize(item.d['size']);
  const meta = [fileKindLabel(stringData(item, 'mime')), size].filter((part) => part !== '');
  return (
    <ItemBox
      view={view}
      type="file"
      label={`File: ${name}`}
      className="bi-card flex flex-row items-center gap-3 overflow-hidden rounded-lg border border-line-2 bg-surface px-3 py-2.5 shadow-sm"
    >
      <span
        aria-hidden="true"
        className="bi-fi grid size-9 flex-none place-items-center rounded-lg bg-accent-soft text-accent-ink"
      >
        <Icon icon={FileText} size={20} />
      </span>
      <div className="bi-fm flex min-w-0 flex-1 flex-col gap-0.5">
        <div className="bi-ct truncate text-[13.5px]/[1.35] font-medium text-fg">{name}</div>
        <div className="bi-desc text-[12px]/[1.4] text-fg-2">{meta.join(' · ')}</div>
      </div>
      {file !== '' && (
        <a
          data-bd-ui=""
          href={boardFileUrl(file)}
          download={name}
          target="_blank"
          rel="noopener noreferrer"
          aria-label={`Download ${name}`}
          title="Download"
          className="bi-dl grid size-7 flex-none cursor-pointer place-items-center rounded-md text-fg-2 shadow-[inset_0_0_0_1px_var(--line-2)] hover:bg-hover hover:text-fg"
        >
          <Icon icon={Download} size={14} />
        </a>
      )}
    </ItemBox>
  );
}
