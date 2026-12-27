import type { Editor } from '@tiptap/core';
import { PluginKey, TextSelection } from '@tiptap/pm/state';
import { useEditorState } from '@tiptap/react';
import { BubbleMenu } from '@tiptap/react/menus';
import { ChevronRight, FileText, Link, MessageSquare, SquareCheckBig } from 'lucide-react';
import { useContext, useState } from 'react';
import { isAllowedHref } from '../../schema/index.ts';
import type { NoteActions } from '../../types.ts';
import { SurfaceIdContext } from '../surface-context.ts';
import { LinkInput } from './LinkInput.tsx';
import type { SlashStore } from './slash-menu.ts';

/**
 * The selection toolbar (mockup `.fmt`, `renderFmt` in mockup/app.js): "Text ›" (turn into), the
 * mark buttons, then Comment and Turn into task. TipTap's `BubbleMenu` positions it under the
 * selection. The "A" button toggles the highlight mark: a text-colour mark is V1 and has no
 * schema entry (UI5 D6).
 */

const toolbarKey = new PluginKey('wraptSelectionToolbar');

type Marks = Record<
  'bold' | 'italic' | 'underline' | 'strike' | 'code' | 'link' | 'highlight',
  boolean
>;

export function SelectionToolbar({
  editor,
  slash,
  actions,
}: {
  editor: Editor;
  slash: SlashStore;
  actions: NoteActions | undefined;
}) {
  const [linkOn, setLinkOn] = useState<string | null>(null);
  const surfaceId = useContext(SurfaceIdContext);
  const active = useEditorState({
    editor,
    selector: ({ editor: ed }): Marks & { from: number; to: number } => ({
      bold: ed.isActive('bold'),
      italic: ed.isActive('italic'),
      underline: ed.isActive('underline'),
      strike: ed.isActive('strike'),
      code: ed.isActive('code'),
      link: ed.isActive('link'),
      highlight: ed.isActive('highlight'),
      from: ed.state.selection.from,
      to: ed.state.selection.to,
    }),
  });
  // A new selection starts with the marks again, not with a half-typed link.
  const linking = linkOn === `${String(active.from)}-${String(active.to)}`;
  const setLinking = (on: boolean): void => {
    setLinkOn(on ? `${String(active.from)}-${String(active.to)}` : null);
  };

  const selectedText = (): string => {
    const { from, to } = editor.state.selection;
    return editor.state.doc.textBetween(from, to, ' ').trim();
  };
  /** The action took the selection elsewhere (a composer, a task): the toolbar has done its job. */
  const hide = (): void => {
    editor.view.dispatch(editor.state.tr.setMeta(toolbarKey, 'hide'));
  };
  const toggle =
    (run: (chain: ReturnType<Editor['chain']>) => { run: () => boolean }) => (): void => {
      run(editor.chain().focus()).run();
    };

  const mark = (
    label: string,
    pressed: boolean,
    onClick: () => void,
    content: React.ReactNode,
    className?: string,
  ) => (
    <button
      type="button"
      aria-label={label}
      title={label}
      aria-pressed={pressed}
      {...(className === undefined ? {} : { className })}
      onClick={onClick}
    >
      {content}
    </button>
  );

  return (
    <BubbleMenu
      editor={editor}
      pluginKey={toolbarKey}
      updateDelay={100}
      shouldShow={({ editor: ed, element, view, state }) => {
        const { selection } = state;
        if (!ed.isEditable || !(selection instanceof TextSelection) || selection.empty)
          return false;
        if (selection.$from.parent.type.spec.code === true) return false;
        if (state.doc.textBetween(selection.from, selection.to).trim() === '') return false;
        if (slash.getState().active) return false;
        return view.hasFocus() || element.contains(document.activeElement);
      }}
      options={{ placement: 'bottom', offset: 8, flip: true, shift: { padding: 8 } }}
      className="fmt"
      data-wrapt-editor-surface={surfaceId}
      role="toolbar"
      aria-label="Text formatting"
      onMouseDown={(event) => {
        // keep the selection while formatting; the link field needs its own focus
        if (!(event.target instanceof HTMLInputElement)) event.preventDefault();
      }}
    >
      <button
        type="button"
        className="fmt-type"
        onClick={() => {
          slash.openTurnInto();
          editor.view.dispatch(editor.state.tr.setMeta(toolbarKey, 'hide'));
        }}
      >
        <FileText size={14} aria-hidden="true" />
        <span>Text</span>
        <ChevronRight className="chev" size={14} aria-hidden="true" />
      </button>
      {linking ? (
        <LinkInput
          initial={(editor.getAttributes('link')['href'] as string | undefined) ?? ''}
          onSubmit={(href) => {
            const chain = editor.chain().focus();
            if (href === '') chain.unsetLink().run();
            else if (isAllowedHref(href)) chain.setLink({ href }).run();
            else return false;
            setLinking(false);
            return true;
          }}
          onCancel={() => {
            setLinking(false);
            editor.commands.focus();
          }}
        />
      ) : (
        <div className="fmt-row">
          {mark(
            'Bold',
            active.bold,
            toggle((c) => c.toggleBold()),
            <b>B</b>,
          )}
          {mark(
            'Italic',
            active.italic,
            toggle((c) => c.toggleItalic()),
            <i>I</i>,
          )}
          {mark(
            'Underline',
            active.underline,
            toggle((c) => c.toggleUnderline()),
            <u>U</u>,
          )}
          {mark(
            'Strikethrough',
            active.strike,
            toggle((c) => c.toggleStrike()),
            <s>S</s>,
          )}
          {mark(
            'Inline code',
            active.code,
            toggle((c) => c.toggleCode()),
            '</>',
            'mono',
          )}
          {mark(
            'Link',
            active.link,
            () => {
              setLinking(true);
            },
            <Link size={14} aria-hidden="true" />,
          )}
          {mark(
            'Highlight',
            active.highlight,
            toggle((c) => c.toggleHighlight()),
            <span className="fmt-a">A</span>,
          )}
          {mark(
            'Clear formatting',
            false,
            toggle((c) => c.unsetAllMarks()),
            <>
              T<sub>x</sub>
            </>,
          )}
        </div>
      )}
      {(actions?.comment !== undefined || actions?.turnIntoTask !== undefined) && (
        <div className="fmt-sep" />
      )}
      {actions?.comment !== undefined && (
        <button
          type="button"
          className="fmt-wide"
          onClick={() => {
            actions.comment?.(selectedText());
            hide();
          }}
        >
          <MessageSquare size={14} aria-hidden="true" />
          Comment
        </button>
      )}
      {actions?.turnIntoTask !== undefined && (
        <button
          type="button"
          className="fmt-wide"
          onClick={() => {
            actions.turnIntoTask?.(selectedText());
            hide();
          }}
        >
          <SquareCheckBig size={14} aria-hidden="true" />
          Turn into task
        </button>
      )}
    </BubbleMenu>
  );
}
