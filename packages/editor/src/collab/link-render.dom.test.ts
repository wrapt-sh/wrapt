import { afterEach, describe, expect, it } from 'vitest';
import * as Y from 'yjs';
import { serializeMarkdown } from '../markdown/index.ts';
import { createMemoryNetwork } from '../testing/index.ts';
import { createPeer, tick, type Peer } from './test-peer.ts';
import { jsonToYDoc, XML_FIELD, yDocToJSON } from './index.ts';

const BAD = 'javascript:alert(1)';

const linkDoc = (href: string) => ({
  type: 'doc',
  content: [
    {
      type: 'paragraph',
      content: [
        { type: 'text', text: 'before ' },
        { type: 'text', text: 'click me', marks: [{ type: 'link', attrs: { href } }] },
        { type: 'text', text: ' after' },
      ],
    },
  ],
});

const peers: Peer[] = [];
afterEach(() => {
  for (const peer of peers.splice(0)) peer.destroy();
});

const anchors = (peer: Peer): HTMLAnchorElement[] => [
  ...peer.editor.view.dom.querySelectorAll<HTMLAnchorElement>('a'),
];

describe('a disallowed link href delivered through Yjs', () => {
  it('present at load: renders an <a> without href', async () => {
    const net = createMemoryNetwork();
    const a = createPeer(net, { seed: (doc) => jsonToYDoc(linkDoc(BAD), doc) });
    peers.push(a);
    await tick();
    const [link, ...more] = anchors(a);
    expect(more).toHaveLength(0);
    expect(link?.textContent).toBe('click me');
    expect(link?.hasAttribute('href')).toBe(false);
    expect(a.editor.getHTML()).not.toContain('javascript');
  });

  it('arriving in a remote update: renders an <a> without href', async () => {
    const net = createMemoryNetwork();
    const a = createPeer(net, {
      seed: (doc) => jsonToYDoc(linkDoc('https://wrapt.example'), doc),
    });
    const remote = createPeer(net);
    peers.push(a, remote);
    await tick();
    expect(anchors(a)[0]?.getAttribute('href')).toBe('https://wrapt.example');

    // The remote client rewrites the mark directly in Yjs, bypassing every input path.
    remote.editor.destroy();
    const paragraph = remote.doc.getXmlFragment(XML_FIELD).get(0) as Y.XmlElement;
    const text = paragraph.get(0) as Y.XmlText;
    text.format('before '.length, 'click me'.length, { link: { href: BAD } });
    await tick();

    const [link, ...more] = anchors(a);
    expect(more).toHaveLength(0);
    expect(link?.textContent).toBe('click me');
    expect(link?.hasAttribute('href')).toBe(false);
    expect(a.editor.getHTML()).not.toContain('javascript');
    // The content is still there, and the guard does not treat a known mark as unknown.
    expect(a.collab.guard.incompatible).toBe(false);
  });

  it('the Markdown serializer writes the text without a link', () => {
    const doc = jsonToYDoc(linkDoc(BAD), new Y.Doc());
    const markdown = serializeMarkdown(yDocToJSON(doc));
    expect(markdown).toBe('before click me after\n');
    expect(markdown).not.toContain('javascript');
  });
});
