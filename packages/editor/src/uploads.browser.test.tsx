import { render, screen, waitFor } from '@testing-library/react';
import { Suspense } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { userEvent } from 'vitest/browser';
import type * as Y from 'yjs';
import { RichTextEditor } from './index.ts';
import { createMemoryNetwork } from './testing/index.ts';
import type { CollabConnector, EditorHostServices } from './types.ts';

/** Real Chromium: a real paste event and a real drop event carrying a File (WK2b B3). */

const TIMEOUT = { timeout: 15000 };
const MAYA = { id: 'user-maya-ortiz', name: 'Maya Ortiz' };
const ID = '0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b';

async function mountNote(uploadFile: EditorHostServices['uploadFile']) {
  const net = createMemoryNetwork();
  let captured: Y.Doc | undefined;
  const connect: CollabConnector = (session) => {
    captured = session.doc;
    return net.connect(session);
  };
  const services: EditorHostServices = {
    searchRefs: () => Promise.resolve([]),
    searchPeople: () => Promise.resolve([]),
    renderChip: (ref) => <a href={`/r/${ref}`}>{ref}</a>,
    openRef: vi.fn(),
    ...(uploadFile === undefined ? {} : { uploadFile }),
  };
  render(
    <Suspense fallback={<p>loading</p>}>
      <RichTextEditor
        preset="note"
        ariaLabel="Note"
        services={services}
        collab={{ docRef: 'N-1', connect, user: MAYA }}
      />
    </Suspense>,
  );
  const box = await screen.findByRole('textbox', { name: 'Note' }, TIMEOUT);
  await waitFor(() => {
    expect(box).toHaveAttribute('aria-readonly', 'false');
  }, TIMEOUT);
  const xml = (): string => {
    if (captured === undefined) throw new Error('no document yet');
    return captured.getXmlFragment('default').toJSON();
  };
  return { box, xml };
}

function transferOf(file: File): DataTransfer {
  const transfer = new DataTransfer();
  transfer.items.add(file);
  return transfer;
}

describe('uploads in a real browser', () => {
  it('a pasted file shows a status, then becomes an image block in the shared document', async () => {
    let release: (() => void) | undefined;
    const uploadFile = vi.fn(
      (file: File) =>
        new Promise<{ url: string; name: string }>((resolve) => {
          release = () => {
            resolve({ url: `harness-file:${ID}`, name: file.name });
          };
        }),
    );
    const { box, xml } = await mountNote(uploadFile);
    await userEvent.click(box);
    await userEvent.keyboard('intro');
    const file = new File([new Uint8Array([137, 80, 78, 71])], 'shot.png', { type: 'image/png' });
    box.dispatchEvent(
      new ClipboardEvent('paste', {
        clipboardData: transferOf(file),
        bubbles: true,
        cancelable: true,
      }),
    );
    expect(uploadFile).toHaveBeenCalledWith(file);
    await waitFor(() => {
      expect(box).toHaveTextContent('Uploading shot.png…');
    });
    expect(screen.getByRole('status')).toHaveTextContent('Uploading shot.png…');
    release?.();
    await waitFor(() => {
      expect(xml()).toContain('<harnessimage');
    }, TIMEOUT);
    expect(xml()).toContain(ID);
    expect(box).not.toHaveTextContent('Uploading');
    expect(xml()).toContain('intro');
  });

  it('a dropped file becomes a file block; a failed upload shows an alert', async () => {
    const uploadFile = vi
      .fn<NonNullable<EditorHostServices['uploadFile']>>()
      .mockResolvedValueOnce({ url: `harness-file:${ID}`, name: 'report.pdf' })
      .mockRejectedValueOnce(new Error('You can only read this note'));
    const { box, xml } = await mountNote(uploadFile);
    await userEvent.click(box);
    const rect = box.getBoundingClientRect();
    const drop = (name: string): void => {
      box.dispatchEvent(
        new DragEvent('drop', {
          dataTransfer: transferOf(new File(['x'], name, { type: 'application/pdf' })),
          clientX: rect.left + 10,
          clientY: rect.top + 10,
          bubbles: true,
          cancelable: true,
        }),
      );
    };
    drop('report.pdf');
    await waitFor(() => {
      expect(xml()).toContain('<harnessfile');
    }, TIMEOUT);
    expect(xml()).toContain('report.pdf');
    drop('other.pdf');
    expect(await screen.findByRole('alert', {}, TIMEOUT)).toHaveTextContent(
      'You can only read this note',
    );
  });
});
