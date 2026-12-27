import { act, render, screen, waitFor } from '@testing-library/react';
import { Awareness } from 'y-protocols/awareness';
import * as Y from 'yjs';
import { beforeAll, describe, expect, it, vi } from 'vitest';
import type { CollabConnection, CollabConnector, CollabSession } from '../collab/types.ts';
import { createMemoryNetwork } from '../testing/index.ts';
import RichTextEditorImpl from './RichTextEditorImpl.tsx';
import { editorIn, makeServices, typeText } from './test-utils.tsx';

beforeAll(() => {
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

const tick = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 0));

/** Wraps a connector so a test can see the sessions and connections the component created. */
function spy(connect: CollabConnector) {
  const sessions: CollabSession[] = [];
  const connections: CollabConnection[] = [];
  const destroyed: CollabConnection[] = [];
  const wrapped: CollabConnector = (session) => {
    sessions.push(session);
    const connection = connect(session);
    connections.push(connection);
    const destroy = connection.destroy.bind(connection);
    connection.destroy = () => {
      destroyed.push(connection);
      destroy();
    };
    return connection;
  };
  return { wrapped, sessions, connections, destroyed };
}

const userA = { id: 'u-maya', name: 'Maya' };
const userB = { id: 'u-noor', name: 'Noor' };

function Pair({
  connectA,
  connectB,
  onChange,
}: {
  connectA: CollabConnector;
  connectB: CollabConnector;
  onChange?: (md: string) => void;
}) {
  return (
    <>
      <div data-testid="a">
        <RichTextEditorImpl
          preset="note"
          collab={{ docRef: 'N-1', connect: connectA, user: userA }}
          ariaLabel="A"
          services={makeServices()}
          {...(onChange ? { onChange } : {})}
        />
      </div>
      <div data-testid="b">
        <RichTextEditorImpl
          preset="note"
          collab={{ docRef: 'N-1', connect: connectB, user: userB }}
          ariaLabel="B"
          services={makeServices()}
          {...(onChange ? { onChange } : {})}
        />
      </div>
    </>
  );
}

describe('collaborative RichTextEditor', () => {
  it('is read-only (with a loading placeholder) until the connection is synced', async () => {
    const net = createMemoryNetwork({ delivery: 'manual' });
    const { container } = render(
      <RichTextEditorImpl
        preset="note"
        collab={{ docRef: 'N-1', connect: net.connect, user: userA }}
        placeholder="Write"
        services={makeServices()}
      />,
    );
    const box = await screen.findByRole('textbox');
    const editor = editorIn(container);
    expect(editor.isEditable).toBe(false);
    expect(box).toHaveAttribute('aria-readonly', 'true');
    expect(box.querySelector('p')).toHaveAttribute('data-placeholder', 'Loading…');
    act(() => {
      net.flush();
    });
    await waitFor(() => {
      expect(editor.isEditable).toBe(true);
    });
    expect(box).toHaveAttribute('aria-readonly', 'false');
    await waitFor(() => {
      expect(box.querySelector('p')).toHaveAttribute('data-placeholder', 'Write');
    });
  });

  it('stays read-only after sync when readOnly is set', async () => {
    const net = createMemoryNetwork();
    const { container } = render(
      <RichTextEditorImpl
        preset="note"
        readOnly
        collab={{ docRef: 'N-1', connect: net.connect, user: userA }}
        services={makeServices()}
      />,
    );
    await screen.findByRole('textbox');
    await tick();
    expect(editorIn(container).isEditable).toBe(false);
  });

  it('two editors converge, and onChange is never called', async () => {
    const net = createMemoryNetwork();
    const onChange = vi.fn();
    render(<Pair connectA={net.connect} connectB={net.connect} onChange={onChange} />);
    await waitFor(() => {
      expect(screen.getAllByRole('textbox')).toHaveLength(2);
    });
    const a = editorIn(screen.getByTestId('a'));
    const b = editorIn(screen.getByTestId('b'));
    await waitFor(() => {
      expect(a.isEditable && b.isEditable).toBe(true);
    });
    a.commands.focus();
    typeText(a, 'from Maya');
    await waitFor(() => {
      expect(screen.getByTestId('b')).toHaveTextContent('from Maya');
    });
    b.commands.focus('end');
    typeText(b, ' and Noor');
    await waitFor(() => {
      expect(screen.getByTestId('a')).toHaveTextContent('from Maya and Noor');
    });
    expect(a.getJSON()).toEqual(b.getJSON());
    await new Promise((r) => setTimeout(r, 250));
    expect(onChange).not.toHaveBeenCalled();
  });

  it('unmounts cleanly: the connection is destroyed and no update reaches the document afterwards', async () => {
    const net = createMemoryNetwork();
    const a = spy(net.connect);
    const peerDoc = new Y.Doc();
    const peer = net.connect({ docRef: 'N-1', doc: peerDoc, awareness: new Awareness(peerDoc) });
    const { unmount } = render(
      <RichTextEditorImpl
        preset="note"
        collab={{ docRef: 'N-1', connect: a.wrapped, user: userA }}
        services={makeServices()}
      />,
    );
    await screen.findByRole('textbox');
    await tick();
    expect(a.sessions).toHaveLength(1);
    const session = a.sessions[0];
    if (session === undefined) throw new Error('no session');
    const doc = session.doc;
    const updates = vi.fn();
    doc.on('update', updates);
    unmount();
    expect(a.destroyed).toEqual(a.connections);
    expect(a.destroyed).toHaveLength(1);
    expect(doc.isDestroyed).toBe(true);
    const before = Y.encodeStateVector(doc);
    // the other peer keeps editing; nothing reaches the unmounted editor's document
    peerDoc.getXmlFragment('default').insert(0, [new Y.XmlElement('paragraph')]);
    await tick();
    expect(Y.encodeStateVector(doc)).toEqual(before);
    expect(updates).not.toHaveBeenCalled();
    peer.destroy();
  });

  it('StrictMode-style remount creates a fresh session and leaves no live connection behind', async () => {
    const net = createMemoryNetwork();
    const a = spy(net.connect);
    const first = render(
      <RichTextEditorImpl
        preset="note"
        collab={{ docRef: 'N-1', connect: a.wrapped, user: userA }}
        services={makeServices()}
      />,
    );
    await screen.findByRole('textbox');
    first.unmount();
    const second = render(
      <RichTextEditorImpl
        preset="note"
        collab={{ docRef: 'N-1', connect: a.wrapped, user: userA }}
        services={makeServices()}
      />,
    );
    await screen.findByRole('textbox');
    expect(a.connections).toHaveLength(2);
    expect(a.destroyed).toEqual([a.connections[0]]);
    second.unmount();
    expect(a.destroyed).toHaveLength(2);
  });

  it('incompatible content from the server turns the editor read-only with an alert and onContentError', async () => {
    const net = createMemoryNetwork();
    const serverDoc = new Y.Doc();
    serverDoc.getXmlFragment('default').insert(0, [new Y.XmlElement('futureNode')]);
    const server = net.connect({
      docRef: 'N-1',
      doc: serverDoc,
      awareness: new Awareness(serverDoc),
    });
    const onContentError = vi.fn();
    const { container } = render(
      <RichTextEditorImpl
        preset="note"
        collab={{ docRef: 'N-1', connect: net.connect, user: userA }}
        onContentError={onContentError}
        services={makeServices()}
      />,
    );
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent(/futureNode/);
    expect(onContentError).toHaveBeenCalledTimes(1);
    expect(onContentError.mock.calls[0]?.[0]).toBeInstanceOf(Error);
    expect(screen.getByRole('textbox')).toHaveAttribute('aria-readonly', 'true');
    expect(editorIn(container).isEditable).toBe(false);
    server.destroy();
  });

  it('collab is supported by the note preset only', async () => {
    const net = createMemoryNetwork();
    const onContentError = vi.fn();
    render(
      <RichTextEditorImpl
        preset="comment"
        collab={{ docRef: 'N-1', connect: net.connect, user: userA }}
        onContentError={onContentError}
        services={makeServices()}
      />,
    );
    expect(await screen.findByRole('alert')).toHaveTextContent(/note preset only/);
    expect(onContentError).toHaveBeenCalled();
  });
});
