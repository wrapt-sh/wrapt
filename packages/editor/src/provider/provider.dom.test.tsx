import { render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import RichTextEditorImpl from '../react/RichTextEditorImpl.tsx';
import { editorIn, makeServices, typeText } from '../react/test-utils.tsx';
import { yDocToJSON } from '../collab/ydoc.ts';
import { createCollabTestServer, type CollabTestServer } from '../testing/index.ts';
import { createCollabClient } from './client.ts';

/** The `note` preset against the collaboration test server, with real timers (jsdom). */

const NOTE = '0198f0a0-1b2c-7d3e-8f40-516273849a01';
const maya = { id: 'u-maya', name: 'Maya Ortiz' };
const tom = { id: 'u-tom', name: 'Tom Becker' };

beforeAll(() => {
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

let server: CollabTestServer;
beforeEach(() => {
  server = createCollabTestServer({ acks: 'auto', flushMs: 20 });
  server.seed(NOTE, { type: 'doc', content: [{ type: 'paragraph' }] });
});
afterEach(() => {
  server.dispose();
});

const clientFor = (userId: string) =>
  createCollabClient({
    url: 'ws://collab.example/api/v1/collab',
    WebSocket: server.socketFactory(userId),
  });

function Editors({
  clients,
}: {
  clients: [ReturnType<typeof clientFor>, ReturnType<typeof clientFor>];
}) {
  return (
    <>
      <div data-testid="maya">
        <RichTextEditorImpl
          preset="note"
          ariaLabel="Maya"
          placeholder="Write"
          collab={{ docRef: NOTE, connect: clients[0].connector, user: maya }}
          services={makeServices()}
        />
      </div>
      <div data-testid="tom">
        <RichTextEditorImpl
          preset="note"
          ariaLabel="Tom"
          placeholder="Write"
          collab={{ docRef: NOTE, connect: clients[1].connector, user: tom }}
          services={makeServices()}
        />
      </div>
    </>
  );
}

describe('RichTextEditor with the collaboration provider', () => {
  it('is read-only with "Loading…" until synced', async () => {
    // A socket that never opens: the provider cannot sync.
    class Stuck {
      binaryType = 'blob';
      onopen = null;
      onmessage = null;
      onclose = null;
      onerror = null;
      send(): void {}
      close(): void {}
    }
    const client = createCollabClient({
      url: 'ws://collab.example/api/v1/collab',
      WebSocket: Stuck,
    });
    const { container } = render(
      <RichTextEditorImpl
        preset="note"
        placeholder="Write"
        collab={{ docRef: NOTE, connect: client.connector, user: maya }}
        services={makeServices()}
      />,
    );
    const box = await screen.findByRole('textbox');
    expect(editorIn(container).isEditable).toBe(false);
    expect(box).toHaveAttribute('aria-readonly', 'true');
    expect(box.querySelector('p')).toHaveAttribute('data-placeholder', 'Loading…');
  });

  it('becomes editable once the server state is applied', async () => {
    const client = clientFor('u-maya');
    const { container } = render(
      <RichTextEditorImpl
        preset="note"
        placeholder="Write"
        collab={{ docRef: NOTE, connect: client.connector, user: maya }}
        services={makeServices()}
      />,
    );
    const box = await screen.findByRole('textbox');
    const editor = editorIn(container);
    await waitFor(() => {
      expect(editor.isEditable).toBe(true);
    });
    await waitFor(() => {
      expect(box.querySelector('p')).toHaveAttribute('data-placeholder', 'Write');
    });
  });

  it('shows typing in one editor in the other, and the remote caret with the name', async () => {
    const clients: [ReturnType<typeof clientFor>, ReturnType<typeof clientFor>] = [
      clientFor('u-maya'),
      clientFor('u-tom'),
    ];
    render(<Editors clients={clients} />);
    await waitFor(() => {
      expect(screen.getAllByRole('textbox')).toHaveLength(2);
    });
    const a = editorIn(screen.getByTestId('maya'));
    const b = editorIn(screen.getByTestId('tom'));
    await waitFor(() => {
      expect(a.isEditable && b.isEditable).toBe(true);
    });

    a.commands.focus();
    typeText(a, 'Hello from Maya');
    await waitFor(() => {
      expect(screen.getByTestId('tom')).toHaveTextContent('Hello from Maya');
    });
    // Only the focused editor has a caret: Maya's, as Tom sees it, carries her name.
    await waitFor(() => {
      const caret = screen.getByTestId('tom').querySelector<HTMLElement>('.wrapt-caret');
      expect(caret?.textContent).toContain('Maya Ortiz');
    });
    b.commands.focus('end');
    typeText(b, ' and Tom');
    await waitFor(() => {
      expect(screen.getByTestId('maya')).toHaveTextContent('Hello from Maya and Tom');
    });
    expect(a.getJSON()).toEqual(b.getJSON());

    await waitFor(() => {
      const caret = screen.getByTestId('maya').querySelector<HTMLElement>('.wrapt-caret');
      expect(caret?.textContent).toContain('Tom Becker');
    });
  });

  it('saves typing to the server document', async () => {
    const clients: [ReturnType<typeof clientFor>, ReturnType<typeof clientFor>] = [
      clientFor('u-maya'),
      clientFor('u-tom'),
    ];
    render(<Editors clients={clients} />);
    await waitFor(() => {
      expect(screen.getAllByRole('textbox')).toHaveLength(2);
    });
    const a = editorIn(screen.getByTestId('maya'));
    await waitFor(() => {
      expect(a.isEditable).toBe(true);
    });
    a.commands.focus();
    typeText(a, 'saved text');
    await waitFor(() => {
      expect(JSON.stringify(yDocToJSON(server.doc(NOTE)))).toContain('saved text');
    });
    expect(screen.getByTestId('tom')).toHaveTextContent('saved text');
  });
});
