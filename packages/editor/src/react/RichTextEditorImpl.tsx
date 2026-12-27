import { EditorContent } from '@tiptap/react';
import { Icon } from '@wrapt/ui';
import { TriangleAlert } from 'lucide-react';
import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { WraptPreset } from '../schema/index.ts';
import type { EditorPreset, RichTextEditorProps } from '../types.ts';
import '../editor.css';
import { ServicesContext } from './context.ts';
import { Counter } from './Counter.tsx';
import { createInstance, type Chunks, type Instance } from './instance.ts';
import { RefPicker } from './RefPicker.tsx';
import { SurfaceIdContext } from './surface-context.ts';
import { Toolbar } from './Toolbar.tsx';

/** The accessible name when neither `ariaLabel` nor `placeholder` is given. */
const PRESET_LABELS: Record<EditorPreset, string> = {
  comment: 'Comment',
  description: 'Description',
  draft: 'Message',
  note: 'Note',
};

/**
 * Loads what the preset needs before the editor exists (D7): the `tables` chunk for `description`
 * and `note`, the `collab` chunk (Yjs and the binding) when `collab` is set.
 */
async function loadChunks(
  preset: WraptPreset,
  collab: boolean,
  floating: boolean,
): Promise<Chunks> {
  if (collab && preset !== 'note') throw new Error('collab is supported by the note preset only');
  const withTables = preset === 'description' || preset === 'note';
  const [tables, note, collabChunk] = await Promise.all([
    withTables ? import('../schema/tables.ts').then((m) => m.tablesExtensions()) : undefined,
    preset === 'note' || floating ? import('./note-chunk.ts') : undefined,
    collab
      ? Promise.all([import('../collab/index.ts'), import('yjs'), import('y-protocols/awareness')])
      : undefined,
  ]);
  return {
    ...(tables === undefined ? {} : { tables }),
    ...(note === undefined ? {} : { note }),
    ...(collabChunk === undefined
      ? {}
      : {
          collab: {
            module: collabChunk[0],
            Y: collabChunk[1],
            Awareness: collabChunk[2].Awareness,
          },
        }),
  };
}

export default function RichTextEditorImpl(props: RichTextEditorProps) {
  const { preset, services, readOnly = false, maxLength } = props;
  const latest = useRef(props);
  useLayoutEffect(() => {
    latest.current = props;
  });
  const [instance, setInstance] = useState<Instance | null>(null);
  const [alert, setAlert] = useState<string | null>(null);

  const label = props.ariaLabel ?? props.placeholder ?? PRESET_LABELS[preset];
  const labelRef = useRef(label);
  useLayoutEffect(() => {
    labelRef.current = label;
  });

  // The floating chrome belongs to the presets that have a toolbar to replace (`note` has none).
  const floating = props.chrome === 'floating' && preset !== 'note';
  const wantCollab = props.collab !== undefined;
  const docRef = props.collab?.docRef;
  const userId = props.collab?.user.id;

  useEffect(() => {
    let disposed = false;
    let destroy: (() => void) | undefined;
    const fail = (error: Error, kind: 'content' | 'start'): void => {
      setAlert(
        kind === 'content'
          ? `This content can't be edited here: ${error.message}. It is read-only so nothing is lost.`
          : `The editor could not start: ${error.message}`,
      );
      latest.current.onContentError?.(error);
    };
    loadChunks(preset, wantCollab, floating).then(
      (chunks) => {
        if (disposed) return;
        try {
          const created = createInstance({
            preset,
            chunks,
            props: () => latest.current,
            initialValue: latest.current.value ?? '',
            onContentError: (error) => {
              fail(error, 'content');
            },
            label: () => labelRef.current,
            floating,
          });
          destroy = () => {
            created.destroy();
          };
          setInstance(created);
        } catch (error) {
          fail(error instanceof Error ? error : new Error(String(error)), 'start');
        }
      },
      (error: unknown) => {
        if (!disposed) fail(error instanceof Error ? error : new Error(String(error)), 'start');
      },
    );
    return () => {
      disposed = true;
      destroy?.();
      setInstance(null);
      setAlert(null);
    };
  }, [preset, wantCollab, floating, docRef, userId]);

  const { value } = props;
  useEffect(() => {
    instance?.setValue(value ?? '');
  }, [instance, value]);

  useEffect(() => {
    instance?.applyEditable();
  }, [instance, readOnly]);

  useEffect(() => {
    instance?.announce();
  }, [instance]);

  // The textbox attributes (name, readonly) are read when the view updates.
  const placeholder = props.placeholder;
  useEffect(() => {
    if (instance === null || instance.editor.isDestroyed) return;
    instance.editor.view.dispatch(
      instance.editor.state.tr.setMeta('forceUpdate', true).setMeta('addToHistory', false),
    );
  }, [instance, label, placeholder]);

  if (instance === null) {
    return (
      <div
        className="wrapt-editor wrapt-editor--loading"
        data-preset={preset}
        aria-busy={alert === null}
      >
        {alert !== null && <Alert message={alert} />}
        <div className="wrapt-skeleton" />
      </div>
    );
  }

  return (
    <ServicesContext.Provider value={services}>
      <SurfaceIdContext.Provider value={props.surfaceId ?? ''}>
        <div
          className="wrapt-editor"
          data-preset={preset}
          data-wrapt-editor-surface={props.surfaceId ?? ''}
          {...(floating ? { 'data-chrome': 'floating' } : {})}
          {...(readOnly ? { 'data-readonly': 'true' } : {})}
        >
          {alert !== null && <Alert message={alert} />}
          {instance.note !== undefined && !floating && (
            <instance.note.UploadStatus store={instance.note.uploads} />
          )}
          {instance.note !== undefined && (
            <instance.note.NoteUI
              editor={instance.editor}
              slash={instance.note.slash}
              uploads={instance.note.uploads}
              services={services}
              readOnly={readOnly}
              actions={props.noteActions}
              floating={floating}
            />
          )}
          {!readOnly && preset !== 'note' && !floating && (
            <Toolbar
              editor={instance.editor}
              preset={preset}
              {...(instance.note !== undefined && services.uploadFile !== undefined
                ? { onFiles: (files: File[]) => instance.note?.uploads.start(files) }
                : {})}
            />
          )}
          <EditorContent editor={instance.editor} className="wrapt-editor__content" />
          {instance.picker !== undefined && <RefPicker store={instance.picker} />}
          {maxLength !== undefined && (
            <div className="wrapt-editor__footer">
              <Counter editor={instance.editor} max={maxLength} />
            </div>
          )}
        </div>
      </SurfaceIdContext.Provider>
    </ServicesContext.Provider>
  );
}

function Alert({ message }: { message: string }) {
  return (
    <div className="wrapt-alert" role="alert">
      <Icon icon={TriangleAlert} />
      <span>{message}</span>
    </div>
  );
}
