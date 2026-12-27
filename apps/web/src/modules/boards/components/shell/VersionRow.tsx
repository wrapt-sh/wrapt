import { Button, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { GitCompare, Trash2 } from 'lucide-react';
import { useMemo } from 'react';
import { PersonName } from '@/shell/sdk';
import { errorDetail } from '../../errors';
import { portableToItems, versionDetailQuery } from '../../versions/api';
import { itemsLabel, versionTitle } from '../../versions/model';
import { VersionSnapshot } from '../../versions/VersionSnapshot';
import type { BoardVersion } from '../../versions/types';
import { formatWhen, relativeWhen } from '../format';

/**
 * One version of the list: name (or "Automatic"), who took it, when, how many items. A click
 * opens the preview: the metadata and a read-only picture of the saved items.
 */
export function VersionRow({
  boardKey,
  version,
  selected,
  canRestore,
  canDelete,
  deleting,
  onSelect,
  onRestore,
  onCompare,
  onDelete,
}: {
  boardKey: string;
  version: BoardVersion;
  selected: boolean;
  canRestore: boolean;
  canDelete: boolean;
  deleting: boolean;
  onSelect: () => void;
  onRestore: () => void;
  /** Opens the compare view with this version as A and the current board as B. */
  onCompare: () => void;
  onDelete: () => void;
}) {
  const title = versionTitle(version);
  return (
    <li className="border-b border-line last:border-b-0">
      <button
        type="button"
        aria-expanded={selected}
        className="flex w-full flex-col gap-0.5 px-3 py-2 text-left hover:bg-hover"
        onClick={onSelect}
      >
        <span className="truncate text-[13px] font-medium text-fg">{title}</span>
        <span className="flex items-center gap-1 text-xs text-fg-3">
          <PersonName userId={version.created_by} className="truncate" />
          <span aria-hidden="true">·</span>
          <time dateTime={version.created_at} title={formatWhen(version.created_at)}>
            {relativeWhen(version.created_at)}
          </time>
          <span aria-hidden="true">·</span>
          <span>{itemsLabel(version.item_count)}</span>
        </span>
      </button>
      {selected && (
        <div
          data-slot="version-preview"
          aria-label={`Preview of ${title}`}
          role="group"
          className="mx-3 mb-2 flex flex-col gap-1.5 rounded-md border border-line bg-bg px-3 py-2 text-xs"
        >
          <p className="text-[13px] font-semibold text-fg">{title}</p>
          <p className="text-fg-2">
            Taken by <PersonName userId={version.created_by} /> on {formatWhen(version.created_at)}
          </p>
          <p className="text-fg-2">{itemsLabel(version.item_count)} on the board at that time.</p>
          <p className="text-fg-3">
            {version.kind === 'manual'
              ? 'Saved by a person.'
              : 'Saved automatically once a day while the board is edited.'}
          </p>
          <SnapshotPicture boardKey={boardKey} version={version} title={title} />
          <div className="flex items-center gap-2 pt-1">
            {canRestore && (
              <Button size="sm" onClick={onRestore}>
                Restore
              </Button>
            )}
            <Button size="sm" variant="ghost" onClick={onCompare}>
              <Icon icon={GitCompare} size={13} /> Compare
            </Button>
            {canDelete && (
              <Button
                size="sm"
                variant="ghost"
                className="text-bad"
                disabled={deleting}
                aria-label={`Delete version ${title}`}
                onClick={onDelete}
              >
                <Icon icon={Trash2} size={13} /> Delete
              </Button>
            )}
          </div>
        </div>
      )}
    </li>
  );
}

/** Fetches the saved items of the version and draws them; loading and failure are shown in place. */
function SnapshotPicture({
  boardKey,
  version,
  title,
}: {
  boardKey: string;
  version: BoardVersion;
  title: string;
}) {
  const detail = useQuery(versionDetailQuery(boardKey, version.id));
  const converted = useMemo(() => {
    if (detail.data === undefined) return undefined;
    try {
      return { items: portableToItems(detail.data.items) };
    } catch {
      return { failed: true as const };
    }
  }, [detail.data]);
  if (detail.isError) {
    return (
      <p role="alert" className="text-bad-ink">
        {errorDetail(detail.error, 'Could not load the snapshot.')}
      </p>
    );
  }
  if (converted === undefined) {
    return (
      <p role="status" className="text-fg-3">
        Loading the snapshot…
      </p>
    );
  }
  if ('failed' in converted) {
    return (
      <p role="alert" className="text-bad-ink">
        This snapshot cannot be shown.
      </p>
    );
  }
  return <VersionSnapshot items={converted.items} title={title} />;
}
