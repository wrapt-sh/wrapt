import { generateHTML, generateJSON, type JSONContent } from '@tiptap/core';
import { describe, expect, it } from 'vitest';
import { wraptExtensions, validateDoc } from './index.ts';

const extensions = wraptExtensions('note');
const FILE = '0190f0c2-1c2e-7a3b-8d4e-5f6a7b8c9d0e';

function roundTrip(doc: JSONContent): JSONContent {
  return generateJSON(generateHTML(doc, extensions), extensions);
}

describe('Wrapt nodes serialize to and from HTML', () => {
  it('round-trips chips, cards, images, files, callouts and details', () => {
    const doc: JSONContent = {
      type: 'doc',
      content: [
        {
          type: 'paragraph',
          attrs: { id: 'abc123def4' },
          content: [
            { type: 'entityRef', attrs: { ref: 'T-205', label: 'the task' } },
            { type: 'text', text: ' ' },
            { type: 'mention', attrs: { handle: 'maya', user_id: null } },
          ],
        },
        { type: 'entityCard', attrs: { ref: 'T-205', display: 'card' } },
        { type: 'childPage', attrs: { note_id: 'N-12' } },
        { type: 'harnessImage', attrs: { file_id: FILE, alt: 'a', caption: 'c', width: 320 } },
        { type: 'harnessFile', attrs: { file_id: FILE, name: 'report.pdf', size: 1024 } },
        {
          type: 'callout',
          attrs: { variant: 'warning' },
          content: [{ type: 'paragraph', content: [{ type: 'text', text: 'careful' }] }],
        },
        {
          type: 'details',
          content: [
            { type: 'detailsSummary', content: [{ type: 'text', text: 'More' }] },
            { type: 'detailsContent', content: [{ type: 'paragraph' }] },
          ],
        },
        {
          type: 'orderedList',
          attrs: { start: 3 },
          content: [{ type: 'listItem', content: [{ type: 'paragraph' }] }],
        },
      ],
    };
    const back = roundTrip(doc);
    expect(validateDoc(back)).toEqual({ ok: true });
    const find = (type: string) => back.content?.find((n) => n.type === type);
    expect(find('entityCard')?.attrs).toMatchObject({ ref: 'T-205', display: 'card' });
    expect(find('childPage')?.attrs).toMatchObject({ note_id: 'N-12' });
    expect(find('harnessImage')?.attrs).toMatchObject({
      file_id: FILE,
      alt: 'a',
      caption: 'c',
      width: 320,
    });
    expect(find('harnessFile')?.attrs).toMatchObject({
      file_id: FILE,
      name: 'report.pdf',
      size: 1024,
    });
    expect(find('callout')?.attrs).toMatchObject({ variant: 'warning' });
    expect(find('orderedList')?.attrs).toEqual({ id: null, start: 3 });
    const inline = find('paragraph')?.content;
    expect(inline?.[0]).toMatchObject({
      type: 'entityRef',
      attrs: { ref: 'T-205', label: 'the task' },
    });
    expect(inline?.[2]).toMatchObject({
      type: 'mention',
      attrs: { handle: 'maya', user_id: null },
    });
    expect(find('paragraph')?.attrs).toEqual({ id: 'abc123def4' });
  });

  it('parses an img only when its file id is a UUID', () => {
    const json = generateJSON('<img data-file-id="../../etc/passwd"><p>x</p>', extensions);
    expect(JSON.stringify(json)).not.toContain('harnessImage');
    const ok = generateJSON(`<img data-file-id="${FILE}">`, extensions);
    expect(JSON.stringify(ok)).toContain('harnessImage');
  });

  it('renders an image without src', () => {
    const html = generateHTML(
      { type: 'doc', content: [{ type: 'harnessImage', attrs: { file_id: FILE } }] },
      extensions,
    );
    expect(html).not.toContain('src=');
  });
});
