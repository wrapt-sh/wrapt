import type { Editor } from '@tiptap/core';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import type { EditorHostServices, EditorPreset } from '../types.ts';
import RichTextEditorImpl from './RichTextEditorImpl.tsx';
import { editorIn, makeServices, typeText } from './test-utils.tsx';

beforeAll(() => {
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
  // jsdom has no hit testing; ProseMirror's own drop handler asks for it
  document.elementFromPoint = () => null;
});

const ID = '0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b';
const ID2 = '0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5c';

type Upload = (file: File) => Promise<{ url: string; name: string }>;
type Deferred = {
  file: File;
  resolve: (url: string) => void;
  reject: (error: Error) => void;
};

/** An `uploadFile` whose calls the test settles by hand. */
function controlled(): { uploadFile: Upload; calls: Deferred[] } {
  const calls: Deferred[] = [];
  const uploadFile: Upload = (file) =>
    new Promise((resolve, reject) => {
      calls.push({
        file,
        resolve: (url) => {
          resolve({ url, name: file.name });
        },
        reject,
      });
    });
  return { uploadFile, calls };
}

async function mount(
  services: Partial<EditorHostServices>,
  props: { preset?: EditorPreset; readOnly?: boolean } = {},
): Promise<{ editor: Editor; root: HTMLElement }> {
  const { container } = render(
    <RichTextEditorImpl
      preset={props.preset ?? 'note'}
      services={makeServices(services)}
      {...(props.readOnly === undefined ? {} : { readOnly: props.readOnly })}
    />,
  );
  await screen.findByRole('textbox');
  const editor = editorIn(container);
  if (props.readOnly !== true) editor.commands.focus('end');
  return { editor, root: container };
}

const file = (name: string, type: string, size = 5): File =>
  new File([new Uint8Array(size)], name, { type });

/** A paste event as a browser delivers it: files and, optionally, text. */
function paste(editor: Editor, files: File[], text?: string): Event {
  const event = new Event('paste', { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'clipboardData', {
    value: {
      files,
      types: [
        ...(files.length > 0 ? ['Files'] : []),
        ...(text === undefined ? [] : ['text/plain']),
      ],
      getData: (type: string) => (type === 'text/plain' ? (text ?? '') : ''),
      items: [],
    },
  });
  act(() => {
    editor.view.dom.dispatchEvent(event);
  });
  return event;
}

function drop(editor: Editor, files: File[]): Event {
  const event = new Event('drop', { bubbles: true, cancelable: true });
  Object.defineProperty(event, 'dataTransfer', {
    value: { files, types: ['Files'], getData: () => '' },
  });
  Object.assign(event, { clientX: 1, clientY: 1 });
  act(() => {
    editor.view.dom.dispatchEvent(event);
  });
  return event;
}

const blocks = (editor: Editor) => editor.getJSON().content;
const settle = (): Promise<void> =>
  act(async () => {
    await Promise.resolve();
  });

describe('the file input', () => {
  it('the file input (opened by the slash menu) exists in note with uploadFile, and nowhere else', async () => {
    const { uploadFile } = controlled();
    const note = await mount({ uploadFile });
    expect(document.querySelector('input[type="file"]')).not.toBeNull();
    note.root.remove();
    document.body.innerHTML = '';
    await mount({}, {});
    expect(document.querySelector('input[type="file"]')).toBeNull();
    document.body.innerHTML = '';
    await mount({ uploadFile }, { preset: 'description' });
    expect(document.querySelector('input[type="file"]')).toBeNull();
  });

  it('opens a multiple-file input and uploads each chosen file', async () => {
    const { uploadFile, calls } = controlled();
    await mount({ uploadFile });
    const input = document.querySelector<HTMLInputElement>('input[type="file"]');
    expect(input).not.toBeNull();
    expect(input?.multiple).toBe(true);
    fireEvent.change(input as HTMLInputElement, {
      target: { files: [file('a.pdf', 'application/pdf'), file('b.png', 'image/png')] },
    });
    expect(calls.map((c) => c.file.name)).toEqual(['a.pdf', 'b.png']);
  });
});

describe('an upload', () => {
  it('shows a status while it runs, then inserts a file block with the id from the url', async () => {
    const { uploadFile, calls } = controlled();
    const { editor } = await mount({ uploadFile });
    typeText(editor, 'before');
    fireEvent.change(document.querySelector('input[type="file"]') as HTMLInputElement, {
      target: { files: [file('report.pdf', 'application/pdf', 1234)] },
    });
    expect(screen.getByRole('status')).toHaveTextContent('Uploading report.pdf…');
    expect(editor.view.dom.textContent).toContain('Uploading report.pdf…');
    await act(async () => {
      calls[0]?.resolve(`harness-file:${ID}`);
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(editor.view.dom.textContent).not.toContain('Uploading');
    });
    expect(screen.getByRole('status')).toHaveTextContent('');
    expect(blocks(editor).find((b) => b.type === 'harnessFile')?.attrs).toMatchObject({
      file_id: ID,
      name: 'report.pdf',
      size: 1234,
    });
  });

  it.each(['image/png', 'image/jpeg', 'image/gif', 'image/webp', 'image/avif'])(
    '%s becomes an image block',
    async (type) => {
      const { uploadFile, calls } = controlled();
      const { editor } = await mount({ uploadFile });
      paste(editor, [file('pic', type)]);
      await act(async () => {
        calls[0]?.resolve(`harness-file:${ID}`);
        await Promise.resolve();
      });
      expect(blocks(editor).map((b) => b.type)).toContain('harnessImage');
      expect(blocks(editor).find((b) => b.type === 'harnessImage')?.attrs?.['file_id']).toBe(ID);
    },
  );

  it('anything else, SVG included, becomes a file block', async () => {
    for (const type of ['image/svg+xml', 'application/zip', '']) {
      document.body.innerHTML = '';
      const { uploadFile, calls } = controlled();
      const { editor } = await mount({ uploadFile });
      paste(editor, [file('x', type)]);
      await act(async () => {
        calls[0]?.resolve(`harness-file:${ID}`);
        await Promise.resolve();
      });
      const kinds = blocks(editor).map((b) => b.type);
      expect(kinds).toContain('harnessFile');
      expect(kinds).not.toContain('harnessImage');
    }
  });

  it('inserts at the position the upload started, mapped through later changes', async () => {
    const { uploadFile, calls } = controlled();
    const { editor } = await mount({ uploadFile });
    typeText(editor, 'one');
    editor.commands.insertContentAt(editor.state.doc.content.size, {
      type: 'paragraph',
      content: [{ type: 'text', text: 'two' }],
    });
    editor.commands.setTextSelection(4);
    paste(editor, [file('a.pdf', 'application/pdf')]);
    // a change before the pending position, as a remote peer's would be
    act(() => {
      editor.view.dispatch(editor.state.tr.insertText('ZZZ', 1));
    });
    await act(async () => {
      calls[0]?.resolve(`harness-file:${ID}`);
      await Promise.resolve();
    });
    const types = blocks(editor).map((b) => b.type);
    expect(types).toEqual(['paragraph', 'harnessFile', 'paragraph']);
    expect(editor.getText()).toContain('ZZZone');
  });

  it('refuses a url that is not harness-file:<uuid>: an alert, nothing inserted', async () => {
    for (const url of [
      'https://files.example/a.pdf',
      'harness-file:not-a-uuid',
      `harness-file:${ID}/extra`,
      `/api/v1/files/${ID}/content`,
    ]) {
      document.body.innerHTML = '';
      const { uploadFile, calls } = controlled();
      const { editor } = await mount({ uploadFile });
      paste(editor, [file('a.pdf', 'application/pdf')]);
      await act(async () => {
        calls[0]?.resolve(url);
        await Promise.resolve();
      });
      expect(screen.getByRole('alert')).toHaveTextContent('a.pdf');
      expect(blocks(editor).map((b) => b.type)).toEqual(['paragraph']);
      expect(editor.view.dom.textContent).not.toContain('Uploading');
    }
  });

  it('a failure removes the status and shows an alert with the message, which can be dismissed', async () => {
    const { uploadFile, calls } = controlled();
    const { editor } = await mount({ uploadFile });
    paste(editor, [file('a.pdf', 'application/pdf')]);
    await act(async () => {
      calls[0]?.reject(new Error('You can only read this note'));
      await Promise.resolve();
    });
    const alert = screen.getByRole('alert');
    expect(alert).toHaveTextContent('You can only read this note');
    expect(editor.view.dom.textContent).not.toContain('Uploading');
    expect(blocks(editor).map((b) => b.type)).toEqual(['paragraph']);
    fireEvent.click(within(alert).getByRole('button', { name: 'Dismiss' }));
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('inserts nothing when editing access is lost during the upload, and says so (M5)', async () => {
    const { uploadFile, calls } = controlled();
    const { editor } = await mount({ uploadFile });
    paste(editor, [file('a.pdf', 'application/pdf')]);
    expect(editor.view.dom.textContent).toContain('Uploading');
    // A role downgrade makes the editor read-only while the file travels.
    act(() => {
      editor.setEditable(false);
    });
    await act(async () => {
      calls[0]?.resolve(`harness-file:${ID}`);
      await Promise.resolve();
    });
    expect(blocks(editor).map((b) => b.type)).toEqual(['paragraph']);
    expect(editor.view.dom.textContent).not.toContain('Uploading');
    expect(screen.queryByRole('status')).toHaveTextContent('');
    expect(screen.getByRole('alert')).toHaveTextContent(
      'Could not upload a.pdf: you can no longer edit this page.',
    );
  });

  it('two uploads settle independently', async () => {
    const { uploadFile, calls } = controlled();
    const { editor } = await mount({ uploadFile });
    paste(editor, [file('a.pdf', 'application/pdf'), file('b.png', 'image/png')]);
    expect(calls).toHaveLength(2);
    await act(async () => {
      calls[1]?.resolve(`harness-file:${ID2}`);
      await Promise.resolve();
    });
    expect(screen.getByRole('status')).toHaveTextContent('Uploading a.pdf…');
    expect(screen.getByRole('status')).not.toHaveTextContent('b.png');
    await act(async () => {
      calls[0]?.reject(new Error('nope'));
      await Promise.resolve();
    });
    expect(blocks(editor).map((b) => b.type)).toContain('harnessImage');
  });

  it('forgets an upload whose place was deleted', async () => {
    const { uploadFile, calls } = controlled();
    const { editor } = await mount({ uploadFile });
    typeText(editor, 'text');
    paste(editor, [file('a.pdf', 'application/pdf')]);
    act(() => {
      editor.commands.clearContent();
    });
    await act(async () => {
      calls[0]?.resolve(`harness-file:${ID}`);
      await Promise.resolve();
    });
    expect(blocks(editor).map((b) => b.type)).toEqual(['paragraph']);
    await settle();
  });
});

describe('paste and drop', () => {
  it('a paste with files only is taken over', async () => {
    const { uploadFile, calls } = controlled();
    const { editor } = await mount({ uploadFile });
    const event = paste(editor, [file('shot.png', 'image/png')]);
    expect(event.defaultPrevented).toBe(true);
    expect(calls).toHaveLength(1);
  });

  it('a paste with text stays a text paste, files or not', async () => {
    const upload = vi.fn<Upload>();
    const { editor } = await mount({ uploadFile: upload });
    paste(editor, [file('cells.png', 'image/png')], 'cells');
    paste(editor, [], 'hello');
    expect(upload).not.toHaveBeenCalled();
    expect(editor.getText()).toBe('cellshello');
  });

  it('a drop of files uploads them and is taken over', async () => {
    const { uploadFile, calls } = controlled();
    const { editor } = await mount({ uploadFile });
    const event = drop(editor, [file('a.pdf', 'application/pdf')]);
    expect(event.defaultPrevented).toBe(true);
    expect(calls).toHaveLength(1);
  });

  it('without uploadFile files are left alone', async () => {
    const { editor } = await mount({});
    expect(paste(editor, [file('a.png', 'image/png')]).defaultPrevented).toBe(false);
    expect(drop(editor, [file('a.png', 'image/png')]).defaultPrevented).toBe(false);
  });

  it('a read-only editor uploads nothing', async () => {
    const upload = vi.fn<Upload>();
    const { editor } = await mount({ uploadFile: upload }, { readOnly: true });
    paste(editor, [file('a.png', 'image/png')]);
    const event = drop(editor, [file('a.png', 'image/png')]);
    expect(upload).not.toHaveBeenCalled();
    // the browser must not navigate to a dropped file either
    expect(event.defaultPrevented).toBe(true);
    expect(blocks(editor).map((b) => b.type)).toEqual(['paragraph']);
  });

  it('other presets never take files', async () => {
    const upload = vi.fn<Upload>();
    const { editor } = await mount({ uploadFile: upload }, { preset: 'description' });
    expect(paste(editor, [file('a.png', 'image/png')]).defaultPrevented).toBe(false);
    expect(upload).not.toHaveBeenCalled();
  });
});
