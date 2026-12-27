import { describe, expect, it } from 'vitest';

const files = import.meta.glob<string>(
  ['./**/*.{ts,tsx}', '!./**/*.test.{ts,tsx}', '!./**/*.stories.tsx'],
  {
    query: '?raw',
    import: 'default',
    eager: true,
  },
);

const PRIMITIVES = [
  'CommandDialog',
  'CommandInput',
  'CommandList',
  'CommandItem',
  'CommandGroup',
  'CommandGroupLabel',
  'CommandEmpty',
  'CommandStatus',
  'CommandFooter',
];

interface Import {
  names: string;
  from: string;
}

function importsOf(source: string): Import[] {
  const found: Import[] = [];
  for (const match of source.matchAll(
    /import\s+(?:type\s+)?([^'"]*?)\s*from\s*['"]([^'"]+)['"]/g,
  )) {
    found.push({ names: match[1] ?? '', from: match[2] ?? '' });
  }
  for (const match of source.matchAll(/import\(\s*['"]([^'"]+)['"]\s*\)/g)) {
    found.push({ names: '', from: match[1] ?? '' });
  }
  return found;
}

describe('src/shell/palette imports palette primitives only from @wrapt/ui', () => {
  const entries = Object.entries(files);

  it('scans the palette sources', () => {
    expect(entries.length).toBeGreaterThan(10);
  });

  it('never imports @base-ui/*, a subpath of @wrapt/ui or a copy of the primitives', () => {
    for (const [file, source] of entries) {
      for (const { from } of importsOf(source)) {
        expect(from, file).not.toMatch(/^@base-ui\//);
        expect(from, file).not.toMatch(/^@wrapt\/ui\/./);
        expect(from, file).not.toMatch(/(^|\/)command(-state)?(\.tsx?)?$/);
        expect(from, file).not.toMatch(/packages\/ui/);
      }
    }
  });

  it('takes every Command* primitive from @wrapt/ui', () => {
    let seen = 0;
    for (const [file, source] of entries) {
      for (const { names, from } of importsOf(source)) {
        for (const primitive of PRIMITIVES) {
          if (new RegExp(`\\b${primitive}\\b`).test(names)) {
            seen += 1;
            expect(from, `${file} imports ${primitive}`).toBe('@wrapt/ui');
          }
        }
      }
    }
    // The dialog, input, list, empty, status and footer parts are the ones the shell uses.
    expect(seen).toBeGreaterThanOrEqual(6);
  });
});
