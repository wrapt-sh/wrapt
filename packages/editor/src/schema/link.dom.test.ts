import { Editor, getSchema } from '@tiptap/core';
import { DOMParser as PMDOMParser } from '@tiptap/pm/model';
import { describe, expect, it } from 'vitest';
import { wraptExtensions } from './index.ts';

function makeEditor(content = '<p>hello</p>') {
  return new Editor({ extensions: wraptExtensions('note'), content });
}

describe('link mark (jsdom)', () => {
  it('setLink refuses a rejected href and applies an allowed one', () => {
    const editor = makeEditor();
    editor.commands.selectAll();
    expect(editor.commands.setLink({ href: 'javascript:alert(1)' })).toBe(false);
    expect(editor.getHTML()).not.toContain('<a');
    expect(editor.commands.setLink({ href: 'https://wrapt.example' })).toBe(true);
    expect(editor.getHTML()).toContain('href="https://wrapt.example"');
    expect(editor.commands.unsetLink()).toBe(true);
    expect(editor.getHTML()).not.toContain('<a');
    editor.destroy();
  });

  it('parseHTML drops a rejected href and keeps an allowed one', () => {
    const schema = getSchema(wraptExtensions('note'));
    const parse = (html: string) => {
      const dom = new window.DOMParser().parseFromString(html, 'text/html').body;
      return PMDOMParser.fromSchema(schema).parse(dom).toJSON() as unknown;
    };
    expect(JSON.stringify(parse('<p><a href="javascript:alert(1)">x</a></p>'))).not.toContain(
      'link',
    );
    expect(JSON.stringify(parse('<p><a>x</a></p>'))).not.toContain('link');
    expect(JSON.stringify(parse('<p><a href="//evil.example">x</a></p>'))).not.toContain('link');
    expect(JSON.stringify(parse('<p><a href="https://wrapt.example">x</a></p>'))).toContain(
      '"link"',
    );
  });
});
