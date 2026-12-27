import type { BoardItem, Ctx2D } from '@wrapt/board-engine';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useEffect, useMemo, useRef, useState } from 'react';
import { browserImage } from '../canvas/export-png';
import { useCardFaceVersion } from '../canvas/cards/use-card-faces';
import { cardFaceResolver } from '../canvas/find/card-face';
import { useCanvasTheme } from '../canvas/theme';
import { errorDetail } from '../errors';
import { relativeWhen } from '../components/format';
import { useBoardOverlay } from '../shortcuts/overlay';
import { portableToItems, versionDetailQuery } from './api';
import { compareBounds, compareOutlines, OUTLINE_COLOURS, paintCompare } from './compare-paint';
import { diffItems, isIdentical, itemKind, itemName, type ItemDiff } from './diff';
import { versionTitle } from './model';
import { loadSnapshotImages, snapshotSize } from './snapshot';
import type { BoardVersion } from './types';
import { useCardEntities } from './VersionSnapshot';

/** The id used in the pickers for the live board (B only). */
export const CURRENT = 'current';

const MAX_WIDTH = 560;
const MAX_HEIGHT = 260;

type Loaded =
  | { state: 'loading' }
  | { state: 'error'; message: string }
  | { state: 'ready'; items: BoardItem[] };

/**
 * The items of one side: the live board for `current`, otherwise the saved version (one GET). The
 * result keeps its identity until an input changes, so the diff and the painting do not rerun.
 */
function useSideItems(boardKey: string, id: string, currentItems: readonly BoardItem[]): Loaded {
  const isCurrent = id === CURRENT;
  const detail = useQuery({
    ...versionDetailQuery(boardKey, isCurrent ? '-' : id),
    enabled: !isCurrent,
  });
  return useMemo<Loaded>(() => {
    if (isCurrent) return { state: 'ready', items: [...currentItems] };
    if (detail.isError) {
      return { state: 'error', message: errorDetail(detail.error, 'Could not load the snapshot.') };
    }
    if (detail.data === undefined) return { state: 'loading' };
    try {
      return { state: 'ready', items: portableToItems(detail.data.items) };
    } catch {
      return { state: 'error', message: 'This snapshot cannot be shown.' };
    }
  }, [isCurrent, currentItems, detail.isError, detail.error, detail.data]);
}

const pickerClass =
  'h-8 w-full rounded-md border border-line bg-surface px-2 text-[13px] text-fg outline-none focus-visible:border-accent';

function VersionPicker({
  label,
  value,
  versions,
  allowCurrent,
  onChange,
}: {
  label: string;
  value: string;
  versions: readonly BoardVersion[];
  allowCurrent: boolean;
  onChange: (id: string) => void;
}) {
  return (
    <label className="flex min-w-0 flex-1 flex-col gap-1 text-xs text-fg-3">
      {label}
      <select
        className={pickerClass}
        value={value}
        onChange={(event) => {
          onChange(event.target.value);
        }}
      >
        {versions.map((version) => (
          <option key={version.id} value={version.id}>
            {versionTitle(version)} · {relativeWhen(version.created_at)}
          </option>
        ))}
        {allowCurrent && <option value={CURRENT}>Current board</option>}
      </select>
    </label>
  );
}

/**
 * Compare two versions, or one version and the current board (BRD-FR-81). Read-only: B is painted
 * (the snapshot painter) with outlines for what was added, changed or removed from A, a legend
 * with counts and a list of the changed items by name. There is no restore here.
 */
export function CompareView({
  boardKey,
  versions,
  initialA,
  initialB,
  currentItems,
  onClose,
}: {
  boardKey: string;
  versions: readonly BoardVersion[];
  initialA: string;
  initialB: string;
  currentItems: readonly BoardItem[];
  onClose: () => void;
}) {
  const close = useBoardOverlay('compare', onClose);
  const [a, setA] = useState(initialA);
  const [b, setB] = useState(initialB);
  const left = useSideItems(boardKey, a, currentItems);
  const right = useSideItems(boardKey, b, currentItems);
  const bothReady = left.state === 'ready' && right.state === 'ready';
  const diff = useMemo(
    () =>
      left.state === 'ready' && right.state === 'ready'
        ? diffItems(left.items, right.items)
        : undefined,
    [left, right],
  );
  const failure = left.state === 'error' ? left : right.state === 'error' ? right : undefined;

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) close();
      }}
    >
      <DialogContent data-slot="compare-view" className="w-[640px] max-w-[calc(100%-32px)]">
        <DialogHeader>
          <DialogTitle>Compare versions</DialogTitle>
          <DialogDescription>Read-only. Outlines show what changed from A to B.</DialogDescription>
        </DialogHeader>
        <DialogBody className="flex flex-col gap-3">
          <div className="flex gap-3">
            <VersionPicker
              label="A (before)"
              value={a}
              versions={versions}
              allowCurrent={false}
              onChange={setA}
            />
            <VersionPicker
              label="B (after)"
              value={b}
              versions={versions}
              allowCurrent
              onChange={setB}
            />
          </div>
          {failure !== undefined && (
            <p role="alert" className="text-sm text-bad-ink">
              {failure.message}
            </p>
          )}
          {failure === undefined && !bothReady && (
            <p role="status" className="text-sm text-fg-3">
              Loading the versions…
            </p>
          )}
          {bothReady && diff !== undefined && (
            <>
              <ComparePicture
                diff={diff}
                a={left.items}
                b={right.items}
                title={`${sideName(b, versions)}, compared with ${sideName(a, versions)}`}
              />
              <Legend diff={diff} />
              <ChangedList diff={diff} a={left.items} b={right.items} />
            </>
          )}
        </DialogBody>
        <DialogFooter>
          <Button onClick={close}>Close</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}

function sideName(id: string, versions: readonly BoardVersion[]): string {
  if (id === CURRENT) return 'Current board';
  const version = versions.find((candidate) => candidate.id === id);
  return version === undefined ? 'Version' : versionTitle(version);
}

/** Legend with counts: added (green), changed (amber), removed (red, dashed). */
export function Legend({ diff }: { diff: ItemDiff }) {
  const entry = (kind: 'added' | 'changed' | 'removed', label: string, count: number) => (
    <span className="inline-flex items-center gap-1.5" data-kind={kind}>
      <i
        aria-hidden="true"
        className="inline-block h-2.5 w-3.5 rounded-[3px] border-2"
        style={{
          borderColor: OUTLINE_COLOURS[kind],
          borderStyle: kind === 'removed' ? 'dashed' : 'solid',
        }}
      />
      {label} <b className="font-semibold text-fg">{count}</b>
    </span>
  );
  return (
    <div role="group" aria-label="Legend" className="flex gap-4 text-[12.5px] text-fg-2">
      {entry('added', 'Added', diff.added.length)}
      {entry('changed', 'Changed', diff.changed.length)}
      {entry('removed', 'Removed', diff.removed.length)}
    </div>
  );
}

/** The changed items by kind and name (never an id), with the fields that changed. */
function ChangedList({
  diff,
  a,
  b,
}: {
  diff: ItemDiff;
  a: readonly BoardItem[];
  b: readonly BoardItem[];
}) {
  // Card titles are read live, so the list follows access changes; a card only one side has is
  // watched here too.
  useCardFaceVersion();
  useCardEntities(a);
  useCardEntities(b);
  if (isIdentical(diff)) {
    return <p className="py-2 text-sm text-fg-2">These two are identical.</p>;
  }
  const rows = [
    ...diff.added.map((item) => ({ item, status: 'added', fields: [] as string[] })),
    ...diff.changed.map((change) => ({
      item: change.after,
      status: 'changed',
      fields: change.fields,
    })),
    ...diff.removed.map((item) => ({ item, status: 'removed', fields: [] as string[] })),
  ];
  return (
    <ul
      aria-label="Changed items"
      className="flex max-h-36 flex-col gap-1.5 overflow-y-auto text-[13px]"
    >
      {rows.map(({ item, status, fields }) => (
        <li key={`${status}-${item.id}`} className="flex items-center gap-2" data-status={status}>
          <b className="truncate font-medium text-fg">{itemName(item, cardFaceResolver)}</b>
          <span className="ml-auto flex-none text-xs text-fg-3">
            {itemKind(item)} · {status}
            {fields.length > 0 ? ` (${fields.join(', ')})` : ''}
          </span>
        </li>
      ))}
    </ul>
  );
}

/** The canvas: B painted with the outlines. */
function ComparePicture({
  diff,
  a,
  b,
  title,
}: {
  diff: ItemDiff;
  a: readonly BoardItem[];
  b: readonly BoardItem[];
  title: string;
}) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const theme = useCanvasTheme();
  const faces = useCardFaceVersion();
  useCardEntities(b);
  const bounds = useMemo(() => compareBounds(b, compareOutlines(diff, a, b)), [diff, a, b]);
  const [images, setImages] = useState<ReadonlyMap<string, unknown>>(() => new Map());
  useEffect(() => {
    let current = true;
    void loadSnapshotImages(b, browserImage).then((loaded) => {
      if (current) setImages(loaded);
    });
    return () => {
      current = false;
    };
  }, [b]);

  useEffect(() => {
    const element = canvas.current;
    if (element === null || bounds === undefined) return;
    const ratio = Math.min(2, window.devicePixelRatio || 1);
    const size = snapshotSize(bounds, MAX_WIDTH, MAX_HEIGHT, ratio);
    element.width = size.width;
    element.height = size.height;
    element.style.width = `${String(size.width / ratio)}px`;
    element.style.height = `${String(size.height / ratio)}px`;
    const ctx = element.getContext('2d');
    if (!ctx) return;
    paintCompare(
      ctx as unknown as Ctx2D,
      diff,
      a,
      b,
      { maxWidth: MAX_WIDTH, maxHeight: MAX_HEIGHT, ratio },
      theme,
      cardFaceResolver,
      (file) => images.get(file),
    );
  }, [diff, a, b, bounds, theme, faces, images]);

  if (bounds === undefined) {
    return <p className="text-sm text-fg-3">Both are empty.</p>;
  }
  return (
    <div className="flex justify-center rounded-lg border border-line bg-sunken p-2">
      <canvas
        ref={canvas}
        data-slot="compare-picture"
        role="img"
        aria-label={title}
        className="max-w-full"
      />
    </div>
  );
}
