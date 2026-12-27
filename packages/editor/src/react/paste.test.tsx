import type { Editor, JSONContent } from '@tiptap/core';
import { render, screen } from '@testing-library/react';
import { beforeAll, describe, expect, it } from 'vitest';
import type { EditorPreset } from '../types.ts';
import RichTextEditorImpl from './RichTextEditorImpl.tsx';
import { blocksOf, editorIn, makeServices } from './test-utils.tsx';

beforeAll(() => {
  const rect = { x: 0, y: 0, width: 0, height: 0, top: 0, left: 0, right: 0, bottom: 0 };
  Range.prototype.getBoundingClientRect = () => ({ ...rect, toJSON: () => rect });
  Range.prototype.getClientRects = () => [] as unknown as DOMRectList;
});

const UUID = '0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b';

async function mount(
  preset: EditorPreset,
  value = '',
): Promise<{ editor: Editor; root: HTMLElement }> {
  const { container } = render(
    <RichTextEditorImpl preset={preset} value={value} services={makeServices()} />,
  );
  await screen.findByRole('textbox');
  const editor = editorIn(container);
  editor.commands.focus('end');
  return { editor, root: container };
}

/** Pastes HTML as a browser clipboard would and returns the resulting document. */
async function pasteInto(
  preset: EditorPreset,
  html: string,
  value = '',
): Promise<{ editor: Editor; json: JSONContent; root: HTMLElement }> {
  const { editor, root } = await mount(preset, value);
  editor.view.pasteHTML(html);
  return { editor, json: editor.getJSON(), root };
}

const types = (json: JSONContent): string[] => {
  const out: string[] = [];
  const walk = (node: JSONContent): void => {
    out.push(node.type ?? '?');
    node.content?.forEach(walk);
  };
  walk(json);
  return out;
};

const text = (editor: Editor): string => editor.state.doc.textContent;

describe('active content never becomes content', () => {
  for (const [name, html] of [
    ['script', '<p>a</p><script>window.pwned = 1</script><p>b</p>'],
    ['style', '<style>p { color: red }</style><p>ab</p>'],
    ['iframe', '<iframe src="https://evil.example/"></iframe><p>ab</p>'],
    ['svg', '<svg onload="alert(1)"><text>boom</text></svg><p>ab</p>'],
    ['template', '<template><p>boom</p></template><p>ab</p>'],
    ['object and embed', '<object data="x.swf"></object><embed src="x.swf"><p>ab</p>'],
    ['math', '<math><mi>boom</mi></math><p>ab</p>'],
  ] as const) {
    it(`${name} is removed with its content`, async () => {
      const { editor } = await pasteInto('note', html);
      expect(text(editor)).not.toContain('boom');
      expect(text(editor)).not.toContain('pwned');
      expect(text(editor)).not.toContain('color');
      expect(text(editor).replace(/\s/g, '')).toMatch(/^(a|b|ab)+$/);
    });
  }

  it('drops event handler and style attributes', async () => {
    const { root, editor } = await pasteInto(
      'note',
      '<p onclick="alert(1)" style="color:red" onmouseover="x()">hello <b onload="y()" style="font-size:99px">bold</b></p>',
    );
    expect(text(editor)).toBe('hello bold');
    const html = root.innerHTML;
    expect(html).not.toMatch(/onclick|onmouseover|onload|style="color|font-size/);
  });

  it('an external image never becomes an img, and no request is made', async () => {
    const { root, editor } = await pasteInto(
      'note',
      '<p>before</p><img src="https://tracker.example/pixel.gif" onerror="alert(1)"><img src=x onerror="alert(1)"><p>after</p>',
    );
    expect(root.querySelector('img')).toBeNull();
    expect(JSON.stringify(editor.getJSON())).not.toContain('harnessImage');
    expect(text(editor)).toContain('before');
  });

  it('keeps a Wrapt image with data-file-id and no src', async () => {
    const { editor, json } = await pasteInto(
      'note',
      `<img data-file-id="${UUID}" alt="chart" src="https://tracker.example/x.png">`,
    );
    const image = json.content?.find((n) => n.type === 'harnessImage');
    expect(image?.attrs).toMatchObject({ file_id: UUID, alt: 'chart' });
    expect(editor.getHTML()).not.toContain('tracker.example');
  });

  it('refuses an image whose data-file-id is not a UUID', async () => {
    const { json } = await pasteInto('note', '<img data-file-id="not-a-uuid" alt="x">');
    expect(types(json)).not.toContain('harnessImage');
  });
});

describe('links', () => {
  for (const href of [
    'javascript:alert(1)',
    'JaVaScRiPt:alert(1)',
    'data:text/html,<script>alert(1)</script>',
    'vbscript:msgbox(1)',
    ' https://leading-space.example/',
    '//evil.example/',
  ]) {
    it(`loses the link for ${JSON.stringify(href)} and keeps the text`, async () => {
      const { editor, json } = await pasteInto('note', `<p><a href="${href}">click me</a></p>`);
      expect(JSON.stringify(json)).not.toContain('"link"');
      expect(text(editor)).toBe('click me');
    });
  }

  it('keeps an allowed link', async () => {
    const { json } = await pasteInto('note', '<p><a href="https://docs.example/a">docs</a></p>');
    expect(JSON.stringify(json)).toContain('"href":"https://docs.example/a"');
  });
});

describe('table cells are flattened into one paragraph (D3)', () => {
  const cellOf = (json: JSONContent, row: number, col: number): JSONContent | undefined =>
    json.content?.find((n) => n.type === 'table')?.content?.[row]?.content?.[col];

  it('a plain table pastes as a table', async () => {
    const { json } = await pasteInto(
      'note',
      '<table><tr><th>a</th><th>b</th></tr><tr><td>1</td><td>2</td></tr></table>',
    );
    expect(types(json)).toContain('table');
    expect(cellOf(json, 1, 1)?.content?.[0]?.content?.[0]?.text).toBe('2');
  });

  it('<td><p>one</p><p>two</p></td> is one cell: one, a hard break, two', async () => {
    const { json } = await pasteInto(
      'note',
      '<table><tr><th>h</th></tr><tr><td><p>one</p><p>two</p></td></tr></table>',
    );
    const cell = cellOf(json, 1, 0);
    expect(cell?.content).toHaveLength(1);
    expect(cell?.content?.[0]?.type).toBe('paragraph');
    expect(cell?.content?.[0]?.content).toEqual([
      { type: 'text', text: 'one' },
      { type: 'hardBreak' },
      { type: 'text', text: 'two' },
    ]);
  });

  it('keeps inline formatting inside the flattened lines', async () => {
    const { json } = await pasteInto(
      'note',
      '<table><tr><th>h</th></tr><tr><td><p><b>one</b></p><h2>two</h2></td></tr></table>',
    );
    const para = cellOf(json, 1, 0)?.content?.[0];
    expect(para?.content?.[0]).toMatchObject({ text: 'one', marks: [{ type: 'bold' }] });
    expect(para?.content?.[2]).toMatchObject({ text: 'two' });
  });

  it('a list in a cell stays in the cell as lines without markers', async () => {
    const { json } = await pasteInto(
      'note',
      '<table><tr><th>h</th></tr><tr><td>intro<ul><li>first</li><li>second<ul><li>nested</li></ul></li></ul></td></tr></table>',
    );
    const cell = cellOf(json, 1, 0);
    expect(cell?.content).toHaveLength(1);
    const lines = (cell?.content?.[0]?.content ?? [])
      .filter((n) => n.type === 'text')
      .map((n) => n.text);
    expect(lines).toEqual(['intro', 'first', 'second', 'nested']);
    expect(types(json)).not.toContain('bulletList');
  });

  it('a nested table in a cell becomes its text joined by " · "', async () => {
    const { json } = await pasteInto(
      'note',
      '<table><tr><th>h</th></tr><tr><td>before<table><tr><td>x</td><td>y</td></tr><tr><td>z</td></tr></table></td></tr></table>',
    );
    const cell = cellOf(json, 1, 0);
    const lines = (cell?.content?.[0]?.content ?? [])
      .filter((n) => n.type === 'text')
      .map((n) => n.text);
    expect(lines).toEqual(['before', 'x · y · z']);
    expect(types(json).filter((t) => t === 'table')).toHaveLength(1);
  });

  it('merged cells are split into single cells (canonicalizeDoc step 4)', async () => {
    const { json } = await pasteInto(
      'note',
      '<table><tr><th colspan="2">head</th></tr><tr><td>a</td><td rowspan="2">b</td></tr><tr><td>c</td></tr></table>',
    );
    const table = json.content?.find((n) => n.type === 'table');
    expect(table?.content?.length).toBeGreaterThanOrEqual(3);
    for (const row of table?.content ?? []) {
      expect(row.content).toHaveLength(2);
      for (const cell of row.content ?? []) {
        expect(cell.attrs?.['colspan'] ?? 1).toBe(1);
        expect(cell.attrs?.['rowspan'] ?? 1).toBe(1);
      }
    }
    expect(table?.content?.[0]?.content?.every((c) => c.type === 'tableHeader')).toBe(true);
  });
});

describe('merged cells land in the right columns', () => {
  const rowTexts = (json: JSONContent): string[][] => {
    const table = json.content?.find((n) => n.type === 'table');
    return (table?.content ?? []).map((row) =>
      (row.content ?? []).map((cell) =>
        (cell.content?.[0]?.content ?? []).map((n) => n.text ?? '').join(''),
      ),
    );
  };

  it('a cell spanning A and B puts the next value under C', async () => {
    const { json } = await pasteInto(
      'note',
      '<table><tr><th>A</th><th>B</th><th>C</th></tr><tr><td colspan="2">AB</td><td>C value</td></tr></table>',
    );
    expect(rowTexts(json)).toEqual([
      ['A', 'B', 'C'],
      ['AB', '', 'C value'],
    ]);
  });

  it('a rowspan keeps the cells of the later rows in their columns', async () => {
    const { json } = await pasteInto(
      'note',
      '<table><tr><th>A</th><th>B</th><th>C</th></tr><tr><td rowspan="2">R</td><td>x</td><td>y</td></tr><tr><td>z</td><td>w</td></tr></table>',
    );
    expect(rowTexts(json)).toEqual([
      ['A', 'B', 'C'],
      ['R', 'x', 'y'],
      ['', 'z', 'w'],
    ]);
    const table = json.content?.find((n) => n.type === 'table');
    for (const row of table?.content ?? []) {
      for (const cell of row.content ?? []) {
        expect(cell.attrs?.['colspan'] ?? 1).toBe(1);
        expect(cell.attrs?.['rowspan'] ?? 1).toBe(1);
      }
    }
  });
});

describe('Wrapt elements', () => {
  it('a pasted mention keeps its handle and loses user_id', async () => {
    const { json } = await pasteInto(
      'comment',
      '<p>hi <span data-type="mention" data-handle="maya" data-user-id="u-123">@maya</span></p>',
    );
    const mention = json.content?.[0]?.content?.find((n) => n.type === 'mention');
    expect(mention?.attrs).toEqual({ handle: 'maya', user_id: null });
  });

  it('a chip with a valid ref stays a chip, with the canonical ref', async () => {
    const { json } = await pasteInto(
      'comment',
      '<p>see <span data-type="entity-ref" data-ref="T-205">T-205</span></p>',
    );
    const chip = json.content?.[0]?.content?.find((n) => n.type === 'entityRef');
    expect(chip?.attrs?.['ref']).toBe('T-205');
  });

  it('a chip with a ref parseRef rejects becomes text', async () => {
    const { editor, json } = await pasteInto(
      'comment',
      '<p>see <span data-type="entity-ref" data-ref="not a ref!">oops</span></p>',
    );
    expect(types(json)).not.toContain('entityRef');
    expect(text(editor)).toContain('oops');
  });

  it('a card with an invalid ref becomes text', async () => {
    const { json } = await pasteInto('note', '<div data-type="entity-card" data-ref="???"></div>');
    expect(types(json)).not.toContain('entityCard');
  });

  it('a Wrapt file with a non-UUID id is dropped', async () => {
    const { json } = await pasteInto(
      'note',
      '<div data-type="harness-file" data-file-id="x" data-name="a.pdf">a.pdf</div>',
    );
    expect(types(json)).not.toContain('harnessFile');
  });
});

describe('headings', () => {
  it('h4 to h6 become level 3 in note', async () => {
    const { json } = await pasteInto('note', '<h4>four</h4><h6>six</h6>');
    const levels = (json.content ?? [])
      .filter((n) => n.type === 'heading')
      .map((n) => n.attrs?.['level'] as number);
    expect(levels).toEqual([3, 3]);
  });

  it('description has levels 2 and 3 only: h1 becomes 2', async () => {
    const { json } = await pasteInto('description', '<h1>one</h1><h2>two</h2><h5>five</h5>');
    const levels = (json.content ?? [])
      .filter((n) => n.type === 'heading')
      .map((n) => n.attrs?.['level'] as number);
    expect(levels).toEqual([2, 2, 3]);
  });
});

describe('plain text stays text', () => {
  it('HTML-looking and Markdown-looking text is literal', async () => {
    const { editor } = await mount('note');
    editor.view.pasteText('# not a heading <b>x</b> **y**');
    expect(blocksOf(editor)[0]?.type).toBe('paragraph');
    expect(text(editor)).toBe('# not a heading <b>x</b> **y**');
  });
});

describe('the preset filter (D2)', () => {
  const blocks = `
    <h2>Title</h2>
    <p>text with <mark>highlight</mark> and <u>underline</u></p>
    <table><tr><th>a</th><th>b</th></tr><tr><td>1</td><td>2</td></tr></table>
    <div data-type="callout" data-variant="warning"><p>careful</p></div>
    <div data-type="entity-card" data-ref="T-205"></div>
    <div data-type="child-page" data-note-id="N-12"></div>
    <img data-file-id="${UUID}" alt="chart">
    <div data-type="harness-file" data-file-id="${UUID}" data-name="report.pdf">report.pdf</div>
    <blockquote><p>quoted</p></blockquote>
    <hr>
    <ul data-type="taskList"><li data-type="taskItem" data-checked="true"><p>done</p></li></ul>`;
  const allowed = new Set([
    'doc',
    'paragraph',
    'text',
    'hardBreak',
    'bulletList',
    'orderedList',
    'listItem',
    'codeBlock',
    'entityRef',
    'mention',
  ]);

  it('comment: everything outside the preset becomes allowed content', async () => {
    const { json, editor } = await pasteInto('comment', blocks);
    for (const t of types(json)) expect(allowed.has(t), t).toBe(true);
    const marks = JSON.stringify(json).match(/"type":"(underline|highlight)"/g);
    expect(marks).toBeNull();
    const body = text(editor);
    for (const part of [
      'Title',
      'highlight',
      'a · b',
      '1 · 2',
      'careful',
      'chart',
      'report.pdf',
      'quoted',
      'done',
    ]) {
      expect(body).toContain(part);
    }
    // cards and child pages become chips, headings paragraphs, tables one paragraph per row
    expect(JSON.stringify(json)).toContain('"ref":"T-205"');
    expect(JSON.stringify(json)).toContain('"ref":"N-12"');
    expect(types(json)).not.toContain('heading');
  });

  it('draft: only paragraphs, text, hard breaks and mentions', async () => {
    const { json, editor } = await pasteInto(
      'draft',
      `${blocks}<pre>line1\nline2</pre><ul><li>item</li></ul>`,
    );
    const draftAllowed = new Set(['doc', 'paragraph', 'text', 'hardBreak', 'mention']);
    for (const t of types(json)) expect(draftAllowed.has(t), t).toBe(true);
    expect(JSON.stringify(json)).not.toContain('"marks"');
    for (const part of ['Title', 'a · b', 'careful', 'T-205', 'line1', 'line2', 'item']) {
      expect(text(editor)).toContain(part);
    }
  });

  it('draft keeps links', async () => {
    const { json } = await pasteInto('draft', '<p><a href="https://docs.example/">docs</a></p>');
    expect(JSON.stringify(json)).toContain('"link"');
  });

  it('description: callouts, cards and files become allowed content; tables and highlights stay', async () => {
    const { json } = await pasteInto('description', blocks);
    const t = types(json);
    expect(t).toContain('table');
    expect(t).toContain('heading');
    expect(t).toContain('taskList');
    expect(t).not.toContain('callout');
    expect(t).not.toContain('harnessImage');
    expect(t).not.toContain('harnessFile');
    expect(JSON.stringify(json)).toContain('"highlight"');
  });

  it('a task list pasted into comment becomes a bullet list', async () => {
    const { json } = await pasteInto(
      'comment',
      '<ul data-type="taskList"><li data-type="taskItem"><p>one</p></li></ul>',
    );
    expect(types(json)).toContain('bulletList');
    expect(types(json)).not.toContain('taskList');
  });
});

describe('copy and paste inside a note keeps everything', () => {
  it('chips, callouts, toggles, cards, child pages, images and files', async () => {
    const { editor } = await mount('note');
    const doc: JSONContent = {
      type: 'doc',
      content: [
        {
          type: 'paragraph',
          content: [
            { type: 'text', text: 'see ' },
            { type: 'entityRef', attrs: { ref: 'T-205' } },
          ],
        },
        {
          type: 'callout',
          attrs: { variant: 'danger' },
          content: [{ type: 'paragraph', content: [{ type: 'text', text: 'careful' }] }],
        },
        {
          type: 'details',
          content: [
            { type: 'detailsSummary', content: [{ type: 'text', text: 'more' }] },
            {
              type: 'detailsContent',
              content: [{ type: 'paragraph', content: [{ type: 'text', text: 'hidden' }] }],
            },
          ],
        },
        { type: 'entityCard', attrs: { ref: 'T-205' } },
        { type: 'childPage', attrs: { note_id: 'N-12' } },
        { type: 'harnessImage', attrs: { file_id: UUID, alt: 'chart', caption: 'Figure 1' } },
        { type: 'harnessFile', attrs: { file_id: UUID, name: 'report.pdf', size: 10 } },
        { type: 'paragraph' },
      ],
    };
    editor.commands.setContent(doc);
    // what the clipboard carries is the schema's HTML
    const html = editor.getHTML();
    editor.commands.clearContent();
    editor.commands.focus('end');
    editor.view.pasteHTML(html);
    const t = types(editor.getJSON());
    for (const kind of [
      'entityRef',
      'callout',
      'details',
      'detailsSummary',
      'entityCard',
      'childPage',
      'harnessImage',
      'harnessFile',
    ]) {
      expect(t, kind).toContain(kind);
    }
    expect(JSON.stringify(editor.getJSON())).toContain('"variant":"danger"');
    expect(JSON.stringify(editor.getJSON())).toContain(UUID);
  });
});

describe('copying wrappers keeps their structure', () => {
  const para = (value: string): JSONContent => ({
    type: 'paragraph',
    content: [{ type: 'text', text: value }],
  });
  const stripIds = (value: unknown): unknown => {
    if (Array.isArray(value)) return value.map(stripIds);
    if (value !== null && typeof value === 'object') {
      const out: Record<string, unknown> = {};
      for (const [key, inner] of Object.entries(value)) {
        if (key === 'attrs' && inner !== null && typeof inner === 'object') {
          const attrs = Object.fromEntries(
            Object.entries(inner as Record<string, unknown>).filter(([k]) => k !== 'id'),
          );
          if (Object.keys(attrs).length > 0) out[key] = attrs;
        } else out[key] = stripIds(inner);
      }
      return out;
    }
    return value;
  };
  const toggle: JSONContent = {
    type: 'details',
    content: [
      { type: 'detailsSummary', content: [{ type: 'text', text: 'more' }] },
      { type: 'detailsContent', content: [para('hidden body'), para('second line')] },
    ],
  };

  it('a toggle in a note keeps its summary and its body inside the toggle', async () => {
    const { editor } = await mount('note');
    editor.commands.setContent({ type: 'doc', content: [toggle, { type: 'paragraph' }] });
    const html = editor.getHTML();
    editor.commands.clearContent();
    editor.commands.focus('end');
    editor.view.pasteHTML(html);
    const pasted = (stripIds(editor.getJSON()) as JSONContent).content?.find(
      (n) => n.type === 'details',
    );
    expect(pasted).toEqual(toggle);
  });

  it('callout, quote, lists, task list and table survive a copy and paste unchanged', async () => {
    const { editor } = await mount('note');
    const content: JSONContent[] = [
      { type: 'callout', attrs: { variant: 'success' }, content: [para('c1'), para('c2')] },
      {
        type: 'blockquote',
        content: [para('q1'), { type: 'bulletList', content: [item('qi')] }],
      },
      {
        type: 'bulletList',
        content: [
          {
            type: 'listItem',
            content: [para('b1'), { type: 'orderedList', content: [item('o1'), item('o2')] }],
          },
        ],
      },
      {
        type: 'taskList',
        content: [
          { type: 'taskItem', attrs: { checked: true }, content: [para('t1')] },
          { type: 'taskItem', attrs: { checked: false }, content: [para('t2')] },
        ],
      },
      {
        type: 'table',
        content: [
          { type: 'tableRow', content: [cellOf('tableHeader', 'h1'), cellOf('tableHeader', 'h2')] },
          { type: 'tableRow', content: [cellOf('tableCell', 'x'), cellOf('tableCell', 'y')] },
        ],
      },
      toggle,
    ];
    editor.commands.setContent({ type: 'doc', content: [...content, { type: 'paragraph' }] });
    const before = stripIds(editor.getJSON()) as JSONContent;
    const html = editor.getHTML();
    editor.commands.clearContent();
    editor.commands.focus('end');
    editor.view.pasteHTML(html);
    const after = stripIds(editor.getJSON()) as JSONContent;
    expect(after.content?.slice(0, content.length)).toEqual(
      before.content?.slice(0, content.length),
    );

    function item(value: string): JSONContent {
      return { type: 'listItem', content: [para(value)] };
    }
    function cellOf(kind: string, value: string): JSONContent {
      return { type: kind, content: [para(value)] };
    }
  });

  it('in a comment a toggle becomes its summary and its body as plain blocks', async () => {
    const { json } = await pasteInto(
      'comment',
      '<details><summary>more</summary><p>hidden body</p><p>second line</p></details>',
    );
    const blocks = (stripIds(json) as JSONContent).content;
    expect(blocks).toEqual([para('more'), para('hidden body'), para('second line')]);
  });
});
