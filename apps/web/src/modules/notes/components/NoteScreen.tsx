import { Button } from '@wrapt/ui';
import type { NoteActions, NoteEditorHandle } from '@wrapt/editor';
import { Link, useNavigate } from '@tanstack/react-router';
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  entityQuery,
  invalidateQueries,
  useCommand,
  useEntity,
  usePluginEnabled,
} from '@/shell/sdk';
import { useNoteActions } from '../actions';
import { usePatchNote } from '../patch';
import { spacesQuery } from '../requests';
import { useSpacePages } from '../tree-data';
import { SHARED_ID, spacePath } from '../tree-model';
import { isInShared } from '../sharing';
import { turnIntoTaskAction } from '../turn-into-task';
import { useTreeUi, type PagePanel, withRows } from '../tree-state';
import type { Note } from '../types';
import type { PageAction } from './PageMenu';
import { canEdit } from './access';
import { AccessNotice, type ReadOnlyWhy } from './AccessNotice';
import { ClosedState } from './ClosedState';
import { copyPageLink, exportMarkdown } from './copy-link';
import { EditingNow } from './EditingNow';
import { LazyIconPopover as IconPopover } from './LazyIconPopover';
import { MoveDialog, ShareDialog } from './LazyDialogs';
import { PageMenuButton } from './PageMenuButton';
import { PageBar } from './PageBar';
import { PageComments } from './PageComments';
import { PageHeader, TITLE_FIELD_ID } from './PageHeader';
import { PageMeta } from './PageMeta';
import { Sidebar } from './Sidebar';
import type { NoteTemplate } from '../templates';
import { SaveIndicator } from './SaveIndicator';
import { useLeaveGuard } from './useLeaveGuard';
import type { BodyConnection } from './NoteBody';
import { BodySkeleton } from './BodySkeleton';
import { useProviderState, useProviderSynced } from '../provider-state';
import { useBlockLink } from './block-link';

// Lazy: the editor, Yjs and the collaboration client stay out of the route chunk (D14).
const NoteBody = lazy(() => import('./NoteBody'));
// Lazy: the starter and its template data load only for an empty page.
const TemplateStarter = lazy(() =>
  import('./TemplateStarter').then((m) => ({ default: m.TemplateStarter })),
);

function focusTitle(): void {
  const field = document.getElementById(TITLE_FIELD_ID) as HTMLTextAreaElement | null;
  field?.focus();
  field?.select();
}

/**
 * `/notes/$key`: the mockup's page (UI5): the sticky page bar, then a 708 px column with the page
 * icon, hover tools, the 40 px title, the quiet meta line, page comments and the body. The side
 * panel holds Agent edits and opens from the page menu (WK2b D5, D7, D8).
 */
export function NoteScreen({ noteKey }: { noteKey: string }) {
  const query = useEntity(noteKey);
  // A tree row is the placeholder of a page that is not loaded yet (`useEntity`); it lacks the
  // page's space and properties, so the screen waits for the page itself.
  const note = query.isPlaceholderData ? undefined : (query.data as Note | undefined);
  if (!note) {
    return (
      <div className="mx-auto flex max-w-[760px] flex-col gap-2 px-8 pt-[34px]">
        <h1 className="text-xl font-semibold">{query.isError ? 'Page not found' : 'Page'}</h1>
        {query.isError ? (
          <p role="alert" className="text-md text-fg-2">
            {noteKey} could not be loaded. It may have been moved to the trash.{' '}
            <Link to="/notes" className="underline">
              Back to notes
            </Link>
          </p>
        ) : (
          <p className="text-md text-fg-2">Loading…</p>
        )}
      </div>
    );
  }
  // Keyed by the page: a draft or a dialog never carries over to another page.
  return <Loaded key={note.key} note={note} onSessionEnded={() => void query.refetch()} />;
}

function Loaded({ note, onSessionEnded }: { note: Note; onSessionEnded: () => void }) {
  const actions = useNoteActions();
  const createChildPage = actions.createChildPage;
  const patch = usePatchNote(note.key);
  const [moveOpen, setMoveOpen] = useState(false);
  // Only the Move dialog needs the pages of every space; the tree loads the expanded ones.
  const { spaces, pages } = useSpacePages({ all: moveOpen });
  const { ui, update } = useTreeUi();
  // The tree loads only expanded spaces, so opening a page opens its space (and, for a teamspace,
  // the section), or Shared, also when they were remembered as closed. The tree then opens the
  // ancestors.
  const spaceId = note.space.id;
  const spaceKind = note.space.kind;
  const inShared = isInShared(note);
  useEffect(() => {
    update((previous) => {
      const path = inShared ? [SHARED_ID] : spacePath({ id: spaceId, kind: spaceKind });
      const closed = path.filter((id) => previous.expansion.get(id) === false);
      if (closed.length === 0) return previous;
      return { ...previous, expansion: withRows(previous.expansion, closed, true) };
    });
  }, [spaceId, spaceKind, inShared, update]);
  const [sharing, setSharing] = useState(ui.shareKey === note.key);
  const shareOnce = ui.shareKey === note.key;
  useEffect(() => {
    if (shareOnce) update((previous) => ({ ...previous, shareKey: null }));
  }, [shareOnce, update]);
  const [iconOpen, setIconOpen] = useState(false);
  const [attaching, setAttaching] = useState(false);
  const [composer, setComposer] = useState<{ open: boolean; draft?: string }>({ open: false });
  const navigate = useNavigate();
  const [handle, setHandle] = useState<NoteEditorHandle | null>(null);
  const [empty, setEmpty] = useState(false);

  const entityTrashed = note.deleted_at !== null;
  const space = spaces.find((s) => s.id === note.space.id);
  // What she may do with the page, and with its place: a share gives only the first (NTS-FR-91).
  const role = note.role;
  const writable = canEdit(role) && !actions.writeState.disabled;
  const movable =
    note.space_role === null ? null : canEdit(note.space_role) && !actions.writeState.disabled;

  // The collaborative body (D8, D9). `bodyKey` remounts it with a fresh Y.Doc.
  const [connection, setConnection] = useState<BodyConnection | null>(null);
  const [bodyKey, setBodyKey] = useState(0);
  const [rejectedShown, setRejectedShown] = useState(false);
  const [closedInfo, setClosedInfo] = useState<{ reason: string; unsaved: boolean } | null>(null);
  const provider = connection?.provider ?? null;
  const state = useProviderState(provider);
  const bodyRef = useRef<HTMLDivElement>(null);
  const synced = useProviderSynced(provider);
  const { missing: sectionMissing, flashId } = useBlockLink(bodyRef, synced);
  if (state?.closed != null && closedInfo === null) {
    setClosedInfo({ reason: state.closed, unsaved: state.unpersisted });
  }
  const [rebuilt, setRebuilt] = useState<unknown>(null);
  if (state?.rejected === true && provider !== rebuilt) {
    // The session became read-only with local content the server will never keep: rebuild the
    // document from the server (D2 "Rejected local content").
    setRebuilt(provider);
    setRejectedShown(true);
    setBodyKey((k) => k + 1);
  }
  const closedReason = closedInfo?.reason ?? null;
  useEffect(() => {
    if (closedReason === 'unauthenticated') onSessionEnded();
  }, [closedReason, onSessionEnded]);

  const trashed = entityTrashed || closedReason === 'trashed';
  const ended = trashed || closedReason !== null;
  // A page that ended has no body, so there is nothing to guard.
  const guard = useLeaveGuard(ended ? null : provider);
  const accessReadOnly = state?.access?.readOnly === true;
  const roleReadOnly = !canEdit(role);
  // Once the leader has said what this session may do, that answer is the body's: a membership
  // change publishes no realtime event, so the page's `role` can lag behind it.
  const bodyReadOnly = state?.access != null ? accessReadOnly : roleReadOnly;
  const leaderRole = state?.access?.role;
  useEffect(() => {
    // The rest of the page (rename, menu, properties) reads the page's role, and its sidebar the
    // spaces': refresh both when the leader's answer differs.
    if (leaderRole !== undefined && leaderRole !== role) {
      const page = entityQuery(note.key)?.queryKey;
      if (page) void invalidateQueries({ queryKey: page, exact: true });
      void invalidateQueries({ queryKey: spacesQuery().queryKey });
    }
  }, [leaderRole, role, note.key]);
  const accessReason = state?.access?.reason;
  const readOnlyWhy: ReadOnlyWhy | null =
    ended || !bodyReadOnly
      ? null
      : accessReadOnly && (accessReason === 'too_large' || accessReason === 'disabled')
        ? accessReason
        : 'role';
  const onConnection = useCallback((next: BodyConnection) => {
    setConnection(next);
  }, []);
  const restore = {
    disabled: actions.restorePending || movable !== true,
    ...(actions.writeState.label ? { title: actions.writeState.label } : {}),
    onClick: () => {
      actions.restorePage(note.key, () => {
        setClosedInfo(null);
        setConnection(null);
        setBodyKey((k) => k + 1);
      });
    },
  };
  const noteKey = note.key;
  const tasksEnabled = usePluginEnabled('tasks');
  const noteActions = useMemo<NoteActions>(
    () => ({
      // The selection becomes a quote in the page composer (UI5 D7).
      comment: (quote) => {
        const text = quote
          .split('\n')
          .map((line) => `> ${line}`)
          .join('\n');
        setComposer({ open: true, draft: `${text}\n\n` });
      },
      // The selection becomes the title of a new task that links back to this page (UI5 D8); not
      // offered while Tasks is off (PL7).
      ...turnIntoTaskAction(tasksEnabled, noteKey, (search) => {
        void navigate({ to: '/tasks', search });
      }),
      // "Page" in the slash menu: a child page under this one (UI5 D3).
      createChildPage: async () => {
        const page = await createChildPage({
          space_id: spaceId,
          parent: noteKey,
          title: 'Untitled',
        });
        return page ? { key: page.key, title: page.title } : null;
      },
    }),
    [navigate, noteKey, spaceId, createChildPage, tasksEnabled],
  );
  const showStarter = !ended && writable && !bodyReadOnly && synced && empty && handle !== null;
  const pickTemplate = (template: NoteTemplate) => {
    // The title follows only when the template went in (the editor refuses a page that is not empty).
    if (handle?.applyTemplate(template.blocks) === true && note.title === 'Untitled') {
      patch.mutate({ title: template.name });
    }
  };
  const readerNote =
    note.space_role === null
      ? 'You can read this page but not change it.'
      : 'You can read this space but not change it.';
  const onPageAction = (action: PageAction) => {
    switch (action) {
      case 'new-subpage':
        actions.createPage({ space_id: note.space.id, parent: note.key, title: 'Untitled' });
        break;
      case 'rename':
        focusTitle();
        break;
      case 'icon':
        setIconOpen(true);
        break;
      case 'move':
        setMoveOpen(true);
        break;
      case 'trash':
        actions.trashPage(note.key);
        break;
      case 'share':
        setSharing(true);
        break;
      case 'copy-link':
        copyPageLink(note.key);
        break;
      case 'export':
        exportMarkdown(note.key);
        break;
      case 'agent-edits':
        setPanel('edits');
        break;
    }
  };
  const selectTitle = ui.newPageKey === note.key;
  useEffect(() => {
    // A page created here opens with its title selected, once.
    if (selectTitle) update((previous) => ({ ...previous, newPageKey: null }));
  }, [selectTitle, update]);

  useCommand({
    id: 'notes.page.rename',
    title: 'Rename page',
    keywords: ['title', note.key],
    when: () => !trashed && writable,
    run: focusTitle,
  });
  useCommand({
    id: 'notes.page.move',
    title: 'Move page…',
    keywords: ['relocate', note.key],
    when: () => !trashed && movable === true,
    run: () => {
      setMoveOpen(true);
    },
  });
  useCommand({
    id: 'notes.page.trash',
    title: 'Move page to trash',
    keywords: ['delete', 'remove', note.key],
    when: () => !trashed && movable === true,
    run: () => {
      actions.trashPage(note.key);
    },
  });

  const iconButton = (
    <Button
      variant="ghost"
      size="icon"
      aria-label="Change icon"
      disabled={trashed || !writable}
      className={
        note.icon
          ? '-ml-1 mb-1.5 h-auto w-max min-w-0 px-1 py-0.5 text-[64px] leading-[1.1]'
          : 'h-[1.2em] w-px min-w-0 border-0 p-0 opacity-0'
      }
      {...(note.icon ? {} : { tabIndex: -1 })}
      onClick={() => {
        setIconOpen(true);
      }}
    >
      {note.icon && <span aria-hidden="true">{note.icon}</span>}
    </Button>
  );
  const showIcon = note.icon !== null || iconOpen;
  function setPanel(next: PagePanel | null) {
    update((previous) => ({ ...previous, panel: next }));
  }
  const iconSlot = showIcon ? (
    iconOpen ? (
      <IconPopover
        noteKey={note.key}
        icon={note.icon}
        trigger={iconButton}
        onClose={() => {
          setIconOpen(false);
        }}
      />
    ) : (
      iconButton
    )
  ) : null;

  return (
    <div className="flex min-h-0 flex-col min-[860px]:h-full min-[860px]:flex-row">
      <div className="flex min-w-0 flex-1 flex-col bg-bg min-[860px]:overflow-y-auto">
        <PageBar
          note={note}
          trashed={trashed}
          onShare={() => {
            setSharing(true);
          }}
          status={
            <>
              {!ended && !bodyReadOnly && state !== null && (
                <SaveIndicator state={state.saveState} leaving={guard.waiting} />
              )}
              {!ended && connection && (
                <EditingNow provider={connection.provider} awareness={connection.awareness} />
              )}
            </>
          }
          menu={
            <PageMenuButton
              writable={writable}
              movable={movable}
              disabledReason={actions.writeState.label ?? (canEdit(role) ? null : readerNote)}
              policy={note.agent_policy}
              effective={note.effective_agent_policy}
              inherited={space?.default_agent_policy ?? note.effective_agent_policy}
              onAction={onPageAction}
              onPolicy={(agent_policy) => {
                patch.mutate({ agent_policy });
              }}
            />
          }
        />
        <article className="group/page relative mx-auto flex w-full max-w-[804px] flex-1 flex-col px-12 pt-[72px] pb-40 max-[640px]:px-5 max-[640px]:pt-8">
          <PageHeader
            title={note.title}
            icon={note.icon}
            iconSlot={iconSlot}
            writable={writable}
            trashed={trashed}
            selectTitle={selectTitle}
            onSaveTitle={(title) => {
              patch.mutate({ title });
            }}
            onAddIcon={() => {
              setIconOpen(true);
            }}
            onAttach={() => {
              setAttaching(true);
            }}
            onComment={() => {
              setComposer({ open: true });
            }}
          />
          {actions.writeState.label && (
            <p className="text-sm text-fg-2">{actions.writeState.label}</p>
          )}
          <PageMeta
            note={note}
            writable={writable && !trashed}
            picking={attaching}
            onPickingChange={setAttaching}
          />
          {!trashed && (
            <PageComments
              noteKey={note.key}
              composerOpen={composer.open}
              {...(composer.draft !== undefined ? { initialDraft: composer.draft } : {})}
              onComposerClose={() => {
                setComposer({ open: false });
              }}
            />
          )}
          <AccessNotice
            readOnly={readOnlyWhy}
            large={!ended && state?.warning === 'large'}
            rejected={rejectedShown && !ended}
          />
          {ended ? (
            <ClosedState
              reason={trashed ? 'trashed' : (closedReason ?? '')}
              unsaved={closedInfo?.unsaved === true}
              {...(canEdit(note.space_role) ? { restore } : {})}
            />
          ) : (
            <>
              {sectionMissing && (
                <p role="status" className="text-sm text-fg-2">
                  That section is no longer on this page
                </p>
              )}
              <div ref={bodyRef} className="mt-[18px]">
                {flashId !== null && (
                  <style data-block-flash={flashId}>
                    {`.ProseMirror [data-id="${flashId.replace(/["\\]/g, '\\$&')}"] { background-color: var(--accent-soft); transition: background-color var(--dur-fast); }`}
                  </style>
                )}
                <Suspense fallback={<BodySkeleton />}>
                  <NoteBody
                    key={`${note.id}:${String(bodyKey)}`}
                    note={note}
                    readOnly={bodyReadOnly}
                    onConnection={onConnection}
                    onReady={setHandle}
                    onEmptyChange={setEmpty}
                    noteActions={noteActions}
                  />
                </Suspense>
              </div>
            </>
          )}
          {guard.dialog}
          {sharing && !trashed && (
            <ShareDialog
              note={note}
              space={space}
              onClose={() => {
                setSharing(false);
              }}
            />
          )}
          {moveOpen && (
            <MoveDialog
              pageKey={note.key}
              title={note.title}
              fromSpaceId={note.space.id}
              spaces={spaces}
              pages={pages}
              onClose={() => {
                setMoveOpen(false);
              }}
            />
          )}
        </article>
        {showStarter && (
          <Suspense fallback={null}>
            <TemplateStarter onPick={pickTemplate} />
          </Suspense>
        )}
      </div>
      {!trashed && ui.panel !== null && (
        <Sidebar
          noteKey={note.key}
          panel={ui.panel}
          onClose={() => {
            setPanel(null);
          }}
        />
      )}
    </div>
  );
}
