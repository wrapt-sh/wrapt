import { Link, useRouterState } from '@tanstack/react-router';
import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ReactNode,
} from 'react';
import {
  notify,
  useCurrentUser,
  useEntity,
  useFillViewport,
  useOptimisticPatch,
  usePeek,
  usePhoneLayout,
  usePluginEnabled,
  useWriteState,
} from '@/shell/sdk';
import { useBoardActions } from '../../actions';
import { invalidateBoardLists } from '../../invalidation';
import { BoardUi, type BoardUiOptions } from '../../canvas/board-ui';
import { BoardA11y, INSTRUCTIONS_ID } from '../../canvas/a11y/ItemList';
import { Canvas } from '../../canvas/Canvas';
import { registerCardExtensions } from '../../canvas/cards/register';
import { canUseComments, openComments } from '../../canvas/comments/panel-state';
import { CommentsButton } from './CommentsButton';
import { registerCommentsExtensions } from '../../canvas/comments/register';
import { Cursors } from '../../canvas/Cursors';
import { ExtensionSlot } from '../../canvas/extensions';
import { registerFindExtensions } from '../../canvas/find/register';
import { useTagFilterUrl } from '../../canvas/find/tag-filter-url';
import { registerFrameExtensions } from '../../canvas/frames/register';
import { registerFrameTemplateExtensions } from '../../canvas/frames/register-templates';
import { focusItem, itemIdFromHash } from '../../canvas/focus-item';
import { uploadBoardFile } from '../../canvas/image-upload';
import { useOfflineKept } from '../../canvas/offline-session';
import { registerItemExtensions } from '../../canvas/items/register';
import { useBoardShortcuts } from '../../canvas/shortcuts';
import { useBoardShortcutOverrides } from '../../shortcuts/api';
import { BoardUiContext } from '../../canvas/ui-hooks';
import {
  useProviderState,
  useProviderSynced,
  useRebuildingBoardSession,
} from '../../canvas/useBoardSession';
import type { BoardSession } from '../../canvas/session';
import { linkPreview, markOpened, patchBoard } from '../../requests';
import { useBoardThumbnail } from '../../useBoardThumbnail';
import type { BoardRecord } from '../../types';
import { openVersions } from '../../versions/panel-state';
import { registerVersionsExtensions } from '../../versions/register';
import { BoardBar } from './BoardBar';
import { BoardEnded } from './BoardEnded';
import { BoardMenu } from './BoardMenu';
import { Dock } from './Dock';
import { EmptyStart } from './EmptyStart';
import { ExportDialog } from './ExportDialog';
import { FollowBanner } from './FollowBanner';
import { FrameBarButtons } from './FrameBarButtons';
import { Minimap } from './Minimap';
import { PresenceAvatars } from './PresenceAvatars';
import { ShareDialog } from './ShareDialog';
import { StyleToolbarSlot } from './StyleToolbarSlot';
import { useLeaveGuard } from './useLeaveGuard';
import { ZoomControl } from './ZoomControl';

function BoardFrame({ children }: { children: ReactNode }) {
  const frame = useRef<HTMLDivElement>(null);
  useFillViewport(frame, '--board-h');
  return (
    <div ref={frame} className="bd flex h-(--board-h) min-h-0 flex-col">
      {children}
    </div>
  );
}

/**
 * `/boards/$key`: the board screen (mockup `vBoardCanvas`). It loads the board record, opens the
 * collaboration session and renders the page bar and the canvas with its chrome. A board that
 * cannot be loaded says so; the record's rename, star and sharing go through the REST API, the
 * content through the collaboration socket.
 */
export function BoardScreen({ boardKey }: { boardKey: string }) {
  const query = useEntity(boardKey);
  // A list row is the placeholder of a board that is not loaded yet; the screen waits for the record.
  const board = query.isPlaceholderData ? undefined : (query.data as BoardRecord | undefined);
  if (!board) {
    return (
      <div className="mx-auto flex max-w-[760px] flex-col gap-2 px-8 pt-[34px]">
        <h2 className="text-xl font-semibold">{query.isError ? 'Board not found' : 'Board'}</h2>
        {query.isError ? (
          <p role="alert" className="text-md text-fg-2">
            {boardKey} could not be loaded. It may have been moved to the trash, or you may not have
            access.{' '}
            <Link to="/boards" className="underline">
              Back to boards
            </Link>
          </p>
        ) : (
          <p className="text-md text-fg-2">Loading…</p>
        )}
      </div>
    );
  }
  return (
    <BoardFrame>
      <BoardEditor key={board.id} board={board} />
    </BoardFrame>
  );
}

/** Opens the session on the board's UUID (the socket joins by id), then shows the live board. */
function BoardEditor({ board }: { board: BoardRecord }) {
  const user = useCurrentUser();
  // The device keeps the board (BD7b C4) unless the person is a guest. The cached role decides
  // whether a restored board may be edited before the first sync.
  const guest = user.role === 'guest';
  const writable = board.my_role === 'editor' || board.my_role === 'owner';
  const offline = useMemo(() => ({ guest, writable }), [guest, writable]);
  const { session, rejected, tooLarge } = useRebuildingBoardSession(
    board.id,
    { id: user.id, name: user.name },
    { offline },
  );
  if (session === null) {
    return (
      <div role="status" className="p-5 text-md text-fg-2">
        Opening the board…
      </div>
    );
  }
  return <OpenedBoard board={board} session={session} rejected={rejected} tooLarge={tooLarge} />;
}

/**
 * Records the open once the board has synced (the list's "Last opened" order reads it) and
 * refreshes the lists. Recording is best effort: a refusal changes nothing the person sees.
 */
function OpenedBoard({
  board,
  session,
  rejected,
  tooLarge,
}: {
  board: BoardRecord;
  session: BoardSession;
  rejected: boolean;
  tooLarge: boolean;
}) {
  const synced = useProviderSynced(session.provider);
  const key = board.key;
  const recorded = useRef(false);
  useEffect(() => {
    if (!synced || recorded.current) return;
    recorded.current = true;
    void markOpened(key)
      // PF-08: an open mark only moves the lists (recent order); the board, the templates and
      // the shortcuts are not read again.
      .then(() => invalidateBoardLists())
      .catch(() => undefined);
  }, [synced, key]);
  return <LiveBoard board={board} session={session} rejected={rejected} tooLarge={tooLarge} />;
}

function LiveBoard({
  board,
  session,
  rejected,
  tooLarge,
}: {
  board: BoardRecord;
  session: BoardSession;
  rejected: boolean;
  tooLarge: boolean;
}) {
  const writeState = useWriteState();
  // Phone (OS3e): the existing read-only state, no tools. Touch editing is a follow-up.
  const phone = usePhoneLayout();
  const actions = useBoardActions();
  const state = useProviderState(session.provider);
  const synced = useProviderSynced(session.provider);
  const closed = state?.closed ?? null;
  const patch = useOptimisticPatch<BoardRecord>(board.key, {
    module: 'boards',
    collection: 'boards',
    patch: (body, context) => patchBoard(board.key, body, context.idempotencyKey, context.ifMatch),
  });

  // Once the server has said what this session may do, that answer is the canvas's; before it,
  // the record's role. Nothing is editable until the first sync has landed.
  const roleReadOnly = board.my_role === 'viewer' || board.my_role === 'commenter';
  const accessReadOnly = state?.access ? state.access.readOnly : roleReadOnly;
  // A board restored from the device with an editor role in the cached record opens for editing
  // before the first sync (offline reopen, BD7b C4): the server still arbitrates on the join, and
  // a lost role goes through the rejected-session rebuild.
  const ready = synced || session.restored;
  const readOnly = phone || !ready || closed !== null || accessReadOnly;
  const onDevice = useOfflineKept(session.offline);
  const canRename = !readOnly && !writeState.disabled;
  // The list card, the picker and the chip hover show a picture of the board, drawn by editors.
  const canWriteThumbnail = !readOnly && !roleReadOnly;
  useBoardThumbnail(board.key, session, canWriteThumbnail);

  const uploadKey = board.key;
  const openPeek = usePeek().open;
  const options = useMemo<BoardUiOptions>(
    () => ({
      upload: (file, purpose) => uploadBoardFile(uploadKey, file, purpose),
      linkPreview: (url) => linkPreview(uploadKey, url),
      itemLink: (id) => `${window.location.origin}/boards/${uploadKey}#${id}`,
      notify: (title, description) => {
        notify({ title, ...(description === undefined ? {} : { description }) });
      },
      // A click on a Wrapt card opens its entity's drawer.
      openRef: (ref) => {
        void openPeek(ref);
      },
    }),
    [uploadKey, openPeek],
  );
  const ui = useMemo(() => new BoardUi(session, options, true), [session, options]);
  useEffect(() => {
    ui.setReadOnly(readOnly);
  }, [ui, readOnly]);
  useBoardShortcuts(ui, useBoardShortcutOverrides());
  // The frame panel, Present mode and the frame delete question plug into the board screen.
  useLayoutEffect(() => registerFrameExtensions(), []);
  // "Save as template…" in a frame's menu, and the dialog it opens (frame templates, BD7c2).
  useLayoutEffect(
    () => registerFrameTemplateExtensions(board.key, board.my_role),
    [board.key, board.my_role],
  );
  // The find bar (`Cmd+F`) plugs into the overlay slot.
  useLayoutEffect(() => registerFindExtensions(), []);
  // The embed link dialog (the Embed link tool and Edit URL), and `?tag=` for the tag filter.
  useLayoutEffect(() => registerItemExtensions(), []);
  useTagFilterUrl(ui);
  // Wrapt cards (faces, "Add Wrapt item", Convert to task) and the board's comment threads.
  const boardKey = board.key;
  const role = board.my_role ?? undefined;
  // A commenter's document is read-only, but they may start comment threads (ADR-0101).
  const canComment = !phone && synced && closed === null && canUseComments(role);
  useEffect(() => {
    ui.setCanComment(canComment);
  }, [ui, canComment]);
  useLayoutEffect(() => registerCommentsExtensions(boardKey, role), [boardKey, role]);
  // Convert to task is a Tasks call: with Tasks off it is not registered (PL7).
  const tasksEnabled = usePluginEnabled('tasks');
  useLayoutEffect(() => registerCardExtensions(boardKey, tasksEnabled), [boardKey, tasksEnabled]);
  // The version history panel (board menu, "Version history").
  useLayoutEffect(() => registerVersionsExtensions(boardKey, role), [boardKey, role]);
  const [shareOpen, setShareOpen] = useState(false);
  const [exportOpen, setExportOpen] = useState(false);

  // `B-n#itemid` opens the board on that item (once per link, after the document has arrived).
  const hash = useRouterState({ select: (state) => state.location.hash });
  const linked = itemIdFromHash(hash);
  const focused = useRef<string | undefined>(undefined);
  useEffect(() => {
    if (!ready || linked === undefined || focused.current === linked) return;
    focused.current = linked;
    if (!focusItem(ui, linked)) {
      notify({ title: 'That item is no longer on the board' });
    }
  }, [ready, linked, ui]);

  const guard = useLeaveGuard(closed === null ? session.provider : null);
  const rename = useCallback(
    (title: string) => {
      patch.mutate({ title });
    },
    [patch],
  );

  return (
    <BoardUiContext value={ui}>
      <BoardBar
        board={board}
        saveState={state?.saveState ?? 'saved'}
        leaving={guard.waiting}
        onDevice={onDevice}
        compact={phone}
        canRename={canRename}
        onRename={rename}
        onToggleStar={() => {
          actions.toggleStar(board);
        }}
        starDisabled={actions.writeState.disabled}
        avatars={<PresenceAvatars ui={ui} boardKey={board.key} />}
        onShare={() => {
          setShareOpen(true);
        }}
        frames={<FrameBarButtons ui={ui} />}
        {...(canUseComments(role) ? { comments: <CommentsButton /> } : {})}
        menu={
          <BoardMenu
            board={board}
            onExport={() => {
              setExportOpen(true);
            }}
            onVersions={openVersions}
            {...(canUseComments(role) ? { onComments: openComments } : {})}
          />
        }
      />
      {rejected && (
        <p
          role="status"
          className="flex-none border-b border-line bg-bg px-5 py-1.5 text-sm font-medium text-fg"
        >
          Your access changed. Changes that were not saved yet were not kept.
        </p>
      )}
      {tooLarge && (
        <p
          role="status"
          className="flex-none border-b border-line bg-bg px-5 py-1.5 text-sm font-medium text-fg"
        >
          A change was too large for the board and was not kept.
        </p>
      )}
      {phone && (
        <p
          data-slot="view-only"
          className="flex-none border-b border-line bg-sunken px-3 py-2 text-sm text-fg-2"
        >
          View only on phone
        </p>
      )}
      <div className="bd-main flex min-h-0 flex-1">
        {!phone && <ExtensionSlot ui={ui} slot="panels" />}
        <BoardA11y ui={ui} synced={synced} />
        <Canvas ui={ui} overlay={<StyleToolbarSlot ui={ui} />} describedBy={INSTRUCTIONS_ID}>
          <Cursors ui={ui} />
          <FollowBanner ui={ui} />
          {!phone && <Dock ui={ui} />}
          <ZoomControl ui={ui} />
          {!phone && <Minimap ui={ui} />}
          <EmptyStart ui={ui} enabled={!readOnly} />
          {closed !== null && <BoardEnded reason={closed} />}
        </Canvas>
      </div>
      {guard.dialog}
      {shareOpen && (
        <ShareDialog
          board={board}
          onClose={() => {
            setShareOpen(false);
          }}
        />
      )}
      {exportOpen && (
        <ExportDialog
          ui={ui}
          title={board.title}
          onClose={() => {
            setExportOpen(false);
          }}
        />
      )}
    </BoardUiContext>
  );
}
