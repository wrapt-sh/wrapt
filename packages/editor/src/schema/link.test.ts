import { describe, expect, it } from 'vitest';
import { getWraptSchema, isAllowedHref } from './index.ts';

describe('isAllowedHref', () => {
  it.each([
    'https://wrapt.example/a?b=c#d',
    'http://wrapt.example',
    'HTTPS://WRAPT.EXAMPLE',
    'mailto:maya@wrapt.example',
    'harness-file:0190f0c2-1c2e-7a3b-8d4e-5f6a7b8c9d0e',
    '/notes/N-12',
    '/notes/N-12#heading',
    '/path with spaces',
    '/',
  ])('allows %s', (href) => {
    expect(isAllowedHref(href)).toBe(true);
  });

  it.each([
    'javascript:alert(1)',
    'JaVaScRiPt:alert(1)',
    ' javascript:alert(1)',
    ' https://wrapt.example',
    'https://wrapt.example ',
    '\tjavascript:alert(1)',
    'java\nscript:alert(1)',
    'jav\u0000ascript:alert(1)',
    'https://wrapt.example/\u0007',
    '\u0085https://wrapt.example',
    'data:text/html,<script>alert(1)</script>',
    'vbscript:msgbox(1)',
    'file:///etc/passwd',
    '//evil.example',
    '/\\evil.example',
    '\\\\evil.example',
    'relative/path',
    '#fragment',
    '',
    'ftp://wrapt.example',
    'tel:+10000000000',
  ])('rejects %j', (href) => {
    expect(isAllowedHref(href)).toBe(false);
  });

  it('rejects non-strings', () => {
    expect(isAllowedHref(undefined)).toBe(false);
    expect(isAllowedHref(null)).toBe(false);
    expect(isAllowedHref(5)).toBe(false);
  });
});

describe('link mark rendering', () => {
  const mark = (href: unknown) => getWraptSchema().marks['link']?.create({ href });
  const toDOM = (href: unknown) => {
    const m = mark(href);
    if (m === undefined) throw new Error('no link mark');
    return m.type.spec.toDOM?.(m, true);
  };

  it('renders an allowed href with rel and target', () => {
    expect(toDOM('https://wrapt.example')).toEqual([
      'a',
      { href: 'https://wrapt.example', rel: 'noopener noreferrer nofollow', target: '_blank' },
      0,
    ]);
  });

  it('renders a mark built from JSON with a javascript: href as an anchor without href', () => {
    const schema = getWraptSchema();
    const doc = schema.nodeFromJSON({
      type: 'doc',
      content: [
        {
          type: 'paragraph',
          content: [
            {
              type: 'text',
              text: 'x',
              marks: [{ type: 'link', attrs: { href: 'javascript:alert(1)' } }],
            },
          ],
        },
      ],
    });
    const link = doc.firstChild?.firstChild?.marks[0];
    expect(link?.type.name).toBe('link');
    const spec = link?.type.spec.toDOM?.(link, true) as [string, Record<string, string>, 0];
    expect(spec[0]).toBe('a');
    expect(spec[1]).not.toHaveProperty('href');
    expect(JSON.stringify(spec)).not.toContain('javascript');
  });

  it.each(['data:text/html,x', '//evil.example', ' https://x.example', 5, null])(
    'renders %j without href',
    (href) => {
      const spec = toDOM(href) as [string, Record<string, string>, 0];
      expect(spec[1]).not.toHaveProperty('href');
    },
  );
});
