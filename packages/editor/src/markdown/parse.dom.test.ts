import { describe, expect, it } from 'vitest';
import { parseMarkdown } from './parse.ts';
import { loadHtmlCases } from './test-utils.ts';

const cases = loadHtmlCases();

/**
 * In a browser (jsdom here, where `window.DOMParser` exists) the parser must give exactly what it
 * gives in Node. `@tiptap/markdown` parses recognised HTML through DOMParser when there is one and
 * as literal text when not; the Wrapt parser never touches the DOM. `html-cases.json` holds the
 * reviewed result for each HTML-bearing input, and `parse.test.ts` checks the same file in Node.
 */

describe('parseMarkdown in jsdom', () => {
  it('has a DOMParser, so the comparison is meaningful', () => {
    expect(typeof window.DOMParser).toBe('function');
  });

  it.each(cases)('gives the Node result for $input', ({ input, expected }) => {
    expect(parseMarkdown(input)).toEqual(expected);
  });

  it('keeps <p>, <em>, <div> literal and <u> as underline, as in Node', () => {
    const only = (md: string) => parseMarkdown(md).content?.[0]?.content;
    expect(only('<p>hello</p>')).toEqual([{ type: 'text', text: '<p>hello</p>' }]);
    expect(only('<em>x</em>')).toEqual([{ type: 'text', text: '<em>x</em>' }]);
    expect(only('<div>a</div>')).toEqual([{ type: 'text', text: '<div>a</div>' }]);
    expect(only('<u>x</u>')).toEqual([{ type: 'text', text: 'x', marks: [{ type: 'underline' }] }]);
  });
});
