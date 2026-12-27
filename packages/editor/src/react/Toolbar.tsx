import type { Editor } from '@tiptap/core';
import { useEditorState } from '@tiptap/react';
import { Button, Icon } from '@wrapt/ui';
import {
  Bold,
  Code,
  FileCode,
  Heading1,
  Heading2,
  Heading3,
  Highlighter,
  Paperclip,
  Italic,
  List,
  ListOrdered,
  ListTodo,
  Quote,
  Redo2,
  Strikethrough,
  Table,
  Underline,
  Undo2,
  type LucideIcon,
} from 'lucide-react';
import { useRef } from 'react';
import { PRESET_HEADING_LEVELS, PRESETS, type WraptPreset } from '../schema/index.ts';

type Action = {
  id: string;
  label: string;
  icon: LucideIcon;
  /** Present for toggles: reports `aria-pressed`. */
  active?(editor: Editor): boolean;
  run(editor: Editor): unknown;
  /** False disables the button (undo and redo when there is nothing to do). */
  can?(editor: Editor): boolean;
};

const mark = (
  id: string,
  label: string,
  icon: LucideIcon,
  run: (editor: Editor) => void,
): Action => ({ id, label, icon, active: (editor) => editor.isActive(id), run });

const MARKS: Action[] = [
  mark('bold', 'Bold', Bold, (e) => e.chain().focus().toggleBold().run()),
  mark('italic', 'Italic', Italic, (e) => e.chain().focus().toggleItalic().run()),
  mark('underline', 'Underline', Underline, (e) => e.chain().focus().toggleUnderline().run()),
  mark('strike', 'Strikethrough', Strikethrough, (e) => e.chain().focus().toggleStrike().run()),
  mark('highlight', 'Highlight', Highlighter, (e) => e.chain().focus().toggleHighlight().run()),
  mark('code', 'Code', Code, (e) => e.chain().focus().toggleCode().run()),
];

const HEADING_ICONS: Record<number, LucideIcon> = { 1: Heading1, 2: Heading2, 3: Heading3 };

function headingAction(level: 1 | 2 | 3): Action {
  return {
    id: `heading${String(level)}`,
    label: `Heading ${String(level)}`,
    icon: HEADING_ICONS[level] ?? Heading2,
    active: (editor) => editor.isActive('heading', { level }),
    run: (editor) => {
      editor.chain().focus().toggleHeading({ level }).run();
    },
  };
}

const BLOCKS: { node: string; action: Action }[] = [
  {
    node: 'bulletList',
    action: {
      id: 'bulletList',
      label: 'Bulleted list',
      icon: List,
      active: (editor) => editor.isActive('bulletList'),
      run: (editor) => {
        editor.chain().focus().toggleBulletList().run();
      },
    },
  },
  {
    node: 'orderedList',
    action: {
      id: 'orderedList',
      label: 'Numbered list',
      icon: ListOrdered,
      active: (editor) => editor.isActive('orderedList'),
      run: (editor) => {
        editor.chain().focus().toggleOrderedList().run();
      },
    },
  },
  {
    node: 'taskList',
    action: {
      id: 'taskList',
      label: 'Task list',
      icon: ListTodo,
      active: (editor) => editor.isActive('taskList'),
      run: (editor) => {
        editor.chain().focus().toggleTaskList().run();
      },
    },
  },
  {
    node: 'blockquote',
    action: {
      id: 'blockquote',
      label: 'Quote',
      icon: Quote,
      active: (editor) => editor.isActive('blockquote'),
      run: (editor) => {
        editor.chain().focus().toggleBlockquote().run();
      },
    },
  },
  {
    node: 'codeBlock',
    action: {
      id: 'codeBlock',
      label: 'Code block',
      icon: FileCode,
      active: (editor) => editor.isActive('codeBlock'),
      run: (editor) => {
        editor.chain().focus().toggleCodeBlock().run();
      },
    },
  },
  {
    node: 'table',
    action: {
      id: 'table',
      label: 'Insert table',
      icon: Table,
      run: (editor) => {
        editor.chain().focus().insertTable({ rows: 3, cols: 3, withHeaderRow: true }).run();
      },
    },
  },
];

const HISTORY: Action[] = [
  {
    id: 'undo',
    label: 'Undo',
    icon: Undo2,
    run: (editor) => {
      editor.chain().focus().undo().run();
    },
    can: (editor) => editor.can().undo(),
  },
  {
    id: 'redo',
    label: 'Redo',
    icon: Redo2,
    run: (editor) => {
      editor.chain().focus().redo().run();
    },
    can: (editor) => editor.can().redo(),
  },
];

/** The actions of a preset, in toolbar order: marks, headings, blocks, history. */
export function actionsFor(preset: WraptPreset): { formatting: Action[]; history: Action[] } {
  const spec = PRESETS[preset];
  const formatting = [
    ...MARKS.filter((a) => spec.marks.includes(a.id)),
    ...PRESET_HEADING_LEVELS[preset].map((level) => headingAction(level as 1 | 2 | 3)),
    ...BLOCKS.filter((b) => spec.nodes.includes(b.node)).map((b) => b.action),
  ];
  return { formatting, history: HISTORY };
}

type Snapshot = Record<string, { pressed: boolean | undefined; disabled: boolean }>;

/**
 * The formatting toolbar: `@wrapt/ui` ghost icon buttons. A preset with nothing to format
 * (`draft`) has no toolbar at all, and neither does a read-only editor.
 */
export function Toolbar({
  editor,
  preset,
  onFiles,
}: {
  editor: Editor;
  preset: WraptPreset;
  /** `note` with `uploadFile`: adds "Insert image or file". */
  onFiles?: (files: File[]) => void;
}) {
  const fileInput = useRef<HTMLInputElement>(null);
  const { formatting, history } = actionsFor(preset);
  const all = [...formatting, ...history];
  const snapshot = useEditorState({
    editor,
    selector: ({ editor: current }): Snapshot => {
      const out: Snapshot = {};
      for (const action of all) {
        out[action.id] = {
          pressed: action.active === undefined ? undefined : action.active(current),
          disabled: !current.isEditable || (action.can !== undefined && !action.can(current)),
        };
      }
      return out;
    },
  });
  if (formatting.length === 0) return null;
  return (
    <div className="wrapt-toolbar" role="group" aria-label="Formatting">
      {all.map((action) => {
        const state = snapshot[action.id];
        return (
          <Button
            key={action.id}
            variant="ghost"
            size="sm"
            aria-label={action.label}
            {...(state?.pressed === undefined ? {} : { 'aria-pressed': state.pressed })}
            disabled={state?.disabled ?? false}
            // Keep the selection in the editor when a button is pressed.
            onMouseDown={(event) => {
              event.preventDefault();
            }}
            onClick={() => {
              action.run(editor);
            }}
          >
            <Icon icon={action.icon} />
          </Button>
        );
      })}
      {onFiles !== undefined && (
        <>
          <Button
            variant="ghost"
            size="sm"
            aria-label="Insert image or file"
            disabled={!editor.isEditable}
            onMouseDown={(event) => {
              event.preventDefault();
            }}
            onClick={() => {
              fileInput.current?.click();
            }}
          >
            <Icon icon={Paperclip} />
          </Button>
          <input
            ref={fileInput}
            type="file"
            multiple
            hidden
            tabIndex={-1}
            aria-hidden="true"
            onChange={(event) => {
              const input = event.currentTarget;
              const files = Array.from(input.files ?? []);
              input.value = '';
              if (files.length > 0) onFiles(files);
            }}
          />
        </>
      )}
    </div>
  );
}
