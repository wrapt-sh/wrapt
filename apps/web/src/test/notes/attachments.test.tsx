import { File as NodeFile } from 'node:buffer';
import { configure, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { beforeAll, describe, expect, it } from 'vitest';
import { mockFiles } from '@/mocks/files';
import { mockNotes } from '@/mocks/notes';
import { open, setupNotesWorld } from './harness';

/*
 * Attachments from the page screen (WK2b E6, D10): the editor's "Insert image or file" reaches
 * `/api/v1/files` through the page's `uploadFile`, and an inserted image loads through
 * `/api/v1/files/{id}/content`. The upload protocol itself is `files.test.ts`.
 */
setupNotesWorld();

beforeAll(() => {
  configure({ asyncUtilTimeout: 8000 });
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

/** A Node `File`: the store request needs real bytes, which jsdom's `File` does not give `fetch`. */
const makeFile = (bytes: (string | Uint8Array)[], name: string, type: string): File =>
  new NodeFile(bytes, name, { type }) as unknown as File;
const fileInput = () => {
  const input = document.querySelector<HTMLInputElement>('input[type=file]');
  if (!input) throw new Error('no file input');
  return input;
};
const ready = async () => {
  const body = await screen.findByRole('textbox', { name: 'Page body' });
  await waitFor(() => {
    expect(body).toHaveAttribute('contenteditable', 'true');
  });
};

describe('attachments on the page (WK2b E6)', { timeout: 20_000 }, () => {
  it('renders an inserted image through /api/v1/files/{id}/content', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await ready();
    const png = makeFile(
      [new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10])],
      'diagram.png',
      'image/png',
    );
    await user.upload(fileInput(), png);
    await waitFor(() => {
      expect(document.querySelector('.ProseMirror img')).not.toBeNull();
    });
    const image = document.querySelector('.ProseMirror img');
    const id = [...mockFiles.items.keys()][0];
    expect(id).toBeDefined();
    expect(image?.getAttribute('src')).toBe(`/api/v1/files/${String(id)}/content`);
    expect([...mockFiles.uploads.values()][0]?.declared).toMatchObject({
      filename: 'diagram.png',
      purpose: 'image',
      owner_ref: 'N-4',
    });
  });

  it("shows the server's detail when the upload is refused", async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await ready();
    // The person's role dropped to viewer after the page opened: the server refuses the upload.
    const space = [...mockNotes.spaces.values()].find((s) => s.name === 'Product');
    if (!space) throw new Error('fixture space missing');
    space.default_role = 'viewer';
    space.members.clear();
    await user.upload(fileInput(), makeFile(['x'], 'notes.txt', 'text/plain'));
    expect(
      await screen.findByText(
        /Could not upload notes\.txt: You can read this page but not change it\./,
      ),
    ).toBeInTheDocument();
    expect(mockFiles.items.size).toBe(0);
  });

  it('refuses a file over 100 MB without any request', async () => {
    const user = userEvent.setup();
    await open('/notes/N-4');
    await ready();
    const big = makeFile(['x'], 'huge.bin', 'application/octet-stream');
    Object.defineProperty(big, 'size', { value: 100 * 1024 * 1024 + 1 });
    await user.upload(fileInput(), big);
    expect(await screen.findByText(/over 100 MB/)).toBeInTheDocument();
    expect(mockFiles.uploads.size).toBe(0);
  });
});
