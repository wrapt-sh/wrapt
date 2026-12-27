import { Icon, Spinner } from '@wrapt/ui';
import { FilePlus2, FileText, FileX2, Pencil, ArrowRightLeft } from 'lucide-react';
import { lazy, Suspense, useState } from 'react';
import type { FileChange } from '../types';
import { Gutter, MsgShell } from './parts';
import type { FileRow, ToolRow } from './timeline';
import { toolSource } from './tool-icons';
import { useBlob } from './use-blob';

const summaryClass =
  'flex min-w-0 cursor-pointer list-none items-center gap-2 px-2.5 py-1.5 text-fg-2 [&::-webkit-details-marker]:hidden';

/** A tool call: source icon and label, the call, its result; the output opens below (mockup `.tool`). */
export function ToolCard({ row, threadKey }: { row: ToolRow; threadKey: string }) {
  const running = row.status === 'running';
  const [open, setOpen] = useState(running);
  const source = toolSource(row.family, row.module);
  const blob = useBlob(threadKey, row.outputRef, open && row.output === undefined);
  const output = row.output ?? blob.data ?? (running ? row.liveOutput : undefined);
  const result =
    row.status === 'error'
      ? (row.summary ?? 'failed')
      : row.status === 'denied'
        ? (row.summary ?? 'denied')
        : (row.summary ?? '');
  return (
    <MsgShell lead={<Gutter />}>
      <details
        open={open}
        onToggle={(event) => {
          setOpen(event.currentTarget.open);
        }}
        data-status={row.status}
        className="overflow-hidden rounded-md border border-line bg-surface text-sm"
      >
        <summary className={summaryClass}>
          {running ? <Spinner label="Running" /> : <Icon icon={source.icon} size={13} />}
          <span className="rounded-sm bg-sunken px-1.5 py-px text-xs whitespace-nowrap text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]">
            {source.label}
          </span>
          <span className="min-w-0 flex-1 truncate font-mono text-xs text-fg">{row.call}</span>
          {row.inConsole ? <span className="text-xs text-fg-3">in console</span> : null}
          <span
            className={`whitespace-nowrap ${
              row.status === 'error' || row.status === 'denied' ? 'text-bad-ink' : 'text-fg-3'
            }`}
          >
            {result}
            {row.exitCode !== undefined && row.exitCode !== 0
              ? ` · exit ${String(row.exitCode)}`
              : ''}
          </span>
        </summary>
        {output !== undefined ? (
          <pre
            aria-label="Output"
            className="overflow-x-auto border-t border-line bg-bg px-2.5 py-2 font-mono text-xs leading-relaxed whitespace-pre-wrap text-fg-2"
          >
            {output}
          </pre>
        ) : blob.isError ? (
          <p className="border-t border-line px-2.5 py-2 text-fg-3">Could not load the output.</p>
        ) : row.outputRef !== undefined && open ? (
          <p className="border-t border-line px-2.5 py-2 text-fg-3">Loading output…</p>
        ) : null}
      </details>
    </MsgShell>
  );
}

const CHANGE: Record<FileChange, { label: string; icon: typeof FileText }> = {
  created: { label: 'Created', icon: FilePlus2 },
  modified: { label: 'Modified', icon: Pencil },
  deleted: { label: 'Deleted', icon: FileX2 },
  renamed: { label: 'Renamed', icon: ArrowRightLeft },
};

const FileDiff = lazy(() => import('./FileDiff'));

/** A changed file: path, change, +/− counts; the diff opens below through the lazy `CodeDiff`. */
export function FileCard({ row, threadKey }: { row: FileRow; threadKey: string }) {
  const [open, setOpen] = useState(false);
  const change = CHANGE[row.change];
  const blob = useBlob(threadKey, row.diffRef, open && row.diff === undefined);
  const patch = row.diff ?? blob.data;
  return (
    <MsgShell lead={<Gutter />}>
      <details
        open={open}
        onToggle={(event) => {
          setOpen(event.currentTarget.open);
        }}
        className="overflow-hidden rounded-md border border-line bg-surface text-sm"
      >
        <summary className={summaryClass}>
          <Icon icon={change.icon} size={13} />
          <span className="min-w-0 flex-1 truncate font-mono text-xs text-fg">{row.path}</span>
          <span className="text-fg-3">{change.label}</span>
          {row.additions !== undefined ? (
            <span className="font-mono text-xs text-good-ink">{`+${String(row.additions)}`}</span>
          ) : null}
          {row.deletions !== undefined ? (
            <span className="font-mono text-xs text-bad-ink">{`−${String(row.deletions)}`}</span>
          ) : null}
        </summary>
        {open ? (
          <div className="border-t border-line">
            {patch !== undefined ? (
              <Suspense fallback={<p className="px-2.5 py-2 text-fg-3">Loading diff…</p>}>
                <FileDiff patch={patch} path={row.path} />
              </Suspense>
            ) : blob.isError ? (
              <p className="px-2.5 py-2 text-fg-3">Could not load the diff.</p>
            ) : row.diffRef !== undefined ? (
              <p className="px-2.5 py-2 text-fg-3">Loading diff…</p>
            ) : (
              <p className="px-2.5 py-2 text-fg-3">No diff was recorded for this change.</p>
            )}
          </div>
        ) : null}
      </details>
    </MsgShell>
  );
}
