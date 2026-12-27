import { render, screen, waitFor } from '@testing-library/react';
import { Suspense } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { userEvent } from 'vitest/browser';
import type * as Y from 'yjs';
import { RichTextEditor } from './index.ts';
import { createMemoryNetwork } from './testing/index.ts';
import type { CollabConnector, EditorHostServices } from './types.ts';

/** Real Chromium: real keystrokes into the `note` preset under collaboration (WK2b B1). */

const TIMEOUT = { timeout: 15000 };
const MAYA = { id: 'user-maya-ortiz', name: 'Maya Ortiz' };

const services: EditorHostServices = {
  searchRefs: () => Promise.resolve([]),
  searchPeople: () => Promise.resolve([]),
  renderChip: (ref) => <a href={`/r/${ref}`}>{ref}</a>,
  openRef: vi.fn(),
};

async function mountNote(): Promise<{ box: HTMLElement; doc: () => Y.Doc }> {
  const net = createMemoryNetwork();
  let captured: Y.Doc | undefined;
  const connect: CollabConnector = (session) => {
    captured = session.doc;
    return net.connect(session);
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
  return {
    box,
    doc: () => {
      if (captured === undefined) throw new Error('no document yet');
      return captured;
    },
  };
}

describe('input rules in a real browser, under collaboration', () => {
  it('typing "@maya " makes a mention in the shared document', async () => {
    const { box, doc } = await mountNote();
    await userEvent.click(box);
    await userEvent.keyboard('hi @maya ');
    await waitFor(() => {
      expect(box.querySelector('[data-type="mention"][data-handle="maya"]')).not.toBeNull();
    }, TIMEOUT);
    const xml = doc().getXmlFragment('default').toJSON();
    expect(xml).toContain('<mention');
    expect(xml).toContain('handle="maya"');
    expect(xml).not.toContain('@maya </');
  });

  it('typing "[[t-205]]" makes a chip with the canonical ref in the shared document', async () => {
    const { box, doc } = await mountNote();
    await userEvent.click(box);
    await userEvent.keyboard('see [[[[t-205]]'); // `[[` is user-event's escape for one `[`;
    await waitFor(() => {
      expect(doc().getXmlFragment('default').toJSON()).toContain('ref="T-205"');
    }, TIMEOUT);
    expect(doc().getXmlFragment('default').toJSON()).toContain('<entityref');
  });
});
