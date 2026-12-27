import { newIdempotencyKey } from '@wrapt/api-client/query';
import { Button, Icon } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { GitCompare, Plus, X } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import { guardedMutationFn, notify } from '@/shell/sdk';
import { invalidateBoardData } from '../../invalidation';
import { closeComments, useCommentsOpen } from '../../canvas/comments/panel-state';
import { useStoreChange } from '../../canvas/store-hooks';
import { useBoardUiOptional } from '../../canvas/ui-hooks';
import { errorDetail } from '../../errors';
import { deleteVersion, versionsQuery } from '../../versions/api';
import { CompareView, CURRENT } from '../../versions/CompareView';
import { canDeleteVersion, canWriteVersions, versionTitle } from '../../versions/model';
import { closeVersions, useVersionsOpen } from '../../versions/panel-state';
import type { BoardVersion } from '../../versions/types';
import { RestoreDialog } from './RestoreDialog';
import { SaveVersionDialog } from './SaveVersionDialog';
import { VersionRow } from './VersionRow';
import { useSidePanelInset, VERSIONS_PANEL_WIDTH } from '../../canvas/side-panel';

/**
 * The version history (BRD-FR-80): a panel over the right side of the canvas, opened from the
 * board menu. Lists the versions newest first, saves a named version and restores one after a
 * confirmation. Viewers and commenters see the list and the snapshots only; editors may also
 * delete a named version. Mounted through the overlay slot, so it opens only when `versionsOpen` is set.
 */
export function VersionsPanel({ boardKey, role }: { boardKey: string; role: string | undefined }) {
  const open = useVersionsOpen();
  const commentsOpen = useCommentsOpen();
  // The comments panel sits in the same place; opening one closes the other.
  const wasCommentsOpen = useRef(commentsOpen);
  useEffect(() => {
    // Comments opened while the history is open: the history steps aside.
    if (commentsOpen && !wasCommentsOpen.current) closeVersions();
    wasCommentsOpen.current = commentsOpen;
  }, [commentsOpen]);
  useEffect(() => {
    if (open) closeComments();
  }, [open]);
  if (!open) return null;
  return <PanelBody boardKey={boardKey} role={role} />;
}

function PanelBody({ boardKey, role }: { boardKey: string; role: string | undefined }) {
  useSidePanelInset(VERSIONS_PANEL_WIDTH);
  const versions = useQuery(versionsQuery(boardKey));
  const [selected, setSelected] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [restoring, setRestoring] = useState<BoardVersion | null>(null);
  const [comparing, setComparing] = useState<{ a: string; b: string } | null>(null);
  // The live board's items, for "Current board" in the compare view; empty when no board is mounted.
  const store = useBoardUiOptional()?.session.store ?? null;
  const docChange = useStoreChange(store, 'doc');
  // eslint-disable-next-line react-hooks/exhaustive-deps -- `docChange` is the store's item counter
  const currentItems = useMemo(() => store?.sortedItems() ?? [], [store, docChange]);
  const canWrite = canWriteVersions(role);

  const remove = useMutation({
    mutationFn: guardedMutationFn<BoardVersion, undefined>(async (version) => {
      await deleteVersion(boardKey, version.id, newIdempotencyKey());
      return undefined;
    }),
    onSuccess: (_data, version) => {
      invalidateBoardData();
      setSelected(null);
      notify({ title: `Deleted version “${versionTitle(version)}”` });
    },
    onError: (failure: unknown) => {
      notify({
        title: 'Could not delete the version',
        description: errorDetail(failure, 'Try again.'),
      });
    },
  });

  const items = versions.data?.items ?? [];
  // Header "Compare": the two newest versions, or the only version against the current board.
  const compareDefault = (): { a: string; b: string } | null => {
    const [newest, previous] = items;
    if (newest === undefined) return null;
    return previous === undefined ? { a: newest.id, b: CURRENT } : { a: previous.id, b: newest.id };
  };
  return (
    <aside
      data-bd-ui=""
      data-slot="versions-panel"
      aria-label="Version history"
      style={{ width: VERSIONS_PANEL_WIDTH }}
      className="absolute top-3.5 right-3.5 bottom-3.5 flex flex-col overflow-hidden rounded-lg border border-line bg-surface shadow-md"
    >
      <div className="flex flex-none items-center gap-2 border-b border-line px-3 py-2">
        <span className="flex-1 text-[13px] font-semibold text-fg">Version history</span>
        {canWrite && (
          <Button
            size="sm"
            onClick={() => {
              setSaving(true);
            }}
          >
            <Icon icon={Plus} size={13} /> Save version
          </Button>
        )}
        {items.length > 0 && (
          <Button
            size="sm"
            variant="ghost"
            onClick={() => {
              setComparing(compareDefault());
            }}
          >
            <Icon icon={GitCompare} size={13} /> Compare
          </Button>
        )}
        <Button
          variant="ghost"
          size="icon-sm"
          className="size-6 min-w-0 text-fg-3"
          aria-label="Close version history"
          onClick={closeVersions}
        >
          <Icon icon={X} size={14} />
        </Button>
      </div>
      <div className="min-h-0 flex-1 overflow-y-auto">
        {versions.isPending && (
          <p role="status" className="px-3 py-4 text-sm text-fg-2">
            Loading versions…
          </p>
        )}
        {versions.isError && (
          <p role="alert" className="px-3 py-4 text-sm text-bad-ink">
            {errorDetail(versions.error, 'Could not load the versions.')}
          </p>
        )}
        {versions.isSuccess && items.length === 0 && (
          <p className="px-3 py-4 text-sm text-fg-2">
            No versions yet.{canWrite ? ' Save one to keep the board as it is now.' : ''}
          </p>
        )}
        {items.length > 0 && (
          <ul aria-label="Versions">
            {items.map((version) => (
              <VersionRow
                key={version.id}
                boardKey={boardKey}
                version={version}
                selected={selected === version.id}
                canRestore={canWrite}
                canDelete={canDeleteVersion(role, version)}
                deleting={remove.isPending}
                onSelect={() => {
                  setSelected(selected === version.id ? null : version.id);
                }}
                onRestore={() => {
                  setRestoring(version);
                }}
                onCompare={() => {
                  setComparing({ a: version.id, b: CURRENT });
                }}
                onDelete={() => {
                  remove.mutate(version);
                }}
              />
            ))}
          </ul>
        )}
      </div>
      {saving && (
        <SaveVersionDialog
          boardKey={boardKey}
          onClose={() => {
            setSaving(false);
          }}
        />
      )}
      {comparing !== null && (
        <CompareView
          boardKey={boardKey}
          versions={items}
          initialA={comparing.a}
          initialB={comparing.b}
          currentItems={currentItems}
          onClose={() => {
            setComparing(null);
          }}
        />
      )}
      {restoring !== null && (
        <RestoreDialog
          boardKey={boardKey}
          version={restoring}
          onClose={() => {
            setRestoring(null);
          }}
        />
      )}
    </aside>
  );
}
