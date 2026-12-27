import type { CollabConnector, CollabSession, NoteActions, NoteEditorHandle } from '@wrapt/editor';
import { RichTextEditor } from '@wrapt/editor';
import type { WraptYProvider } from '@wrapt/editor/provider';
import { Suspense, useCallback, useMemo } from 'react';
import { useCurrentUser, useEditorServices } from '@/shell/sdk';
import { notesCollab } from '../collab';
import { BodySkeleton } from './BodySkeleton';
import { ChildPageCard } from './ChildPageCard';
import { noteFileUrl, uploadNoteFile } from '../files';
import type { Note } from '../types';

export interface BodyConnection {
  provider: WraptYProvider;
  awareness: CollabSession['awareness'];
}

/**
 * The collaborative page body (WK2b D8): the `note` editor on the page's UUID through the tab's
 * one collaboration client. The screen keys it by the page, so another page gets a new `Y.Doc`,
 * and hands the provider back through `onConnection` for the indicator, the guard and the states.
 * Loaded lazily: this file and `@wrapt/editor/provider` never enter the route chunk (D14).
 */
export default function NoteBody({
  note,
  readOnly,
  onConnection,
  onReady,
  onEmptyChange,
  noteActions,
}: {
  note: Pick<Note, 'id' | 'key'>;
  readOnly: boolean;
  onConnection: (connection: BodyConnection) => void;
  onReady?: (handle: NoteEditorHandle) => void;
  onEmptyChange?: (empty: boolean) => void;
  noteActions?: NoteActions;
}) {
  const user = useCurrentUser();
  const editorServices = useEditorServices();
  const noteKey = note.key;
  const services = useMemo(
    () => ({
      ...editorServices,
      uploadFile: (file: File) => uploadNoteFile(noteKey, file),
      fileUrl: noteFileUrl,
      renderChildPage: (key: string) => <ChildPageCard noteKey={key} />,
    }),
    [editorServices, noteKey],
  );
  const connect = useCallback<CollabConnector>(
    (session) => {
      const provider = notesCollab().connector(session);
      onConnection({ provider, awareness: session.awareness });
      return provider;
    },
    [onConnection],
  );
  const collab = useMemo(
    () => ({ docRef: note.id, connect, user: { id: user.id, name: user.name } }),
    [note.id, connect, user.id, user.name],
  );
  return (
    <Suspense fallback={<BodySkeleton />}>
      <RichTextEditor
        preset="note"
        collab={collab}
        services={services}
        readOnly={readOnly}
        ariaLabel="Page body"
        {...(onReady ? { onReady } : {})}
        {...(onEmptyChange ? { onEmptyChange } : {})}
        {...(noteActions ? { noteActions } : {})}
      />
    </Suspense>
  );
}
