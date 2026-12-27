import { describe, expect, it } from 'vitest';
import {
  BUDGET_KB,
  chunksLoadedBy,
  measure,
  staticClosure,
  table,
  type Manifest,
  type Sizes,
} from './check-size.ts';

/** The shape the build really produces (Rolldown through Vite 8), with invented sizes. */
const MANIFEST: Manifest = {
  'src/index.ts': {
    file: 'assets/index.js',
    src: 'src/index.ts',
    isEntry: true,
    dynamicImports: ['src/react/RichTextEditorImpl.tsx'],
  },
  'src/react/RichTextEditorImpl.tsx': {
    file: 'assets/impl.js',
    src: 'src/react/RichTextEditorImpl.tsx',
    isDynamicEntry: true,
    imports: ['_dist.js'],
    css: ['assets/impl.css'],
    dynamicImports: [
      'src/schema/tables.ts',
      'src/collab/index.ts',
      'src/react/note-chunk.ts',
      '_yjs.js',
      '../../node_modules/.pnpm/y-protocols@1.0.7_yjs@13.6.33/node_modules/y-protocols/awareness.js',
    ],
  },
  '_dist.js': { file: 'assets/dist.js', name: 'dist' },
  // the picker and uploads: only the note preset loads them (WK2b B4)
  'src/react/note-chunk.ts': {
    file: 'assets/note.js',
    src: 'src/react/note-chunk.ts',
    isDynamicEntry: true,
    imports: ['_dist.js'],
  },
  'src/schema/tables.ts': {
    file: 'assets/tables.js',
    src: 'src/schema/tables.ts',
    isDynamicEntry: true,
    imports: ['_dist.js'],
  },
  'src/collab/index.ts': {
    file: 'assets/collab.js',
    src: 'src/collab/index.ts',
    isDynamicEntry: true,
    imports: ['_yjs.js', '_dist.js', 'src/react/RichTextEditorImpl.tsx'],
  },
  // a shared chunk has no `src`; its `name` identifies it
  '_yjs.js': { file: 'assets/yjs.js', name: 'yjs', imports: ['src/react/RichTextEditorImpl.tsx'] },
  '../../node_modules/.pnpm/y-protocols@1.0.7_yjs@13.6.33/node_modules/y-protocols/awareness.js': {
    file: 'assets/awareness.js',
    name: 'awareness',
    src: '../../node_modules/.pnpm/y-protocols@1.0.7_yjs@13.6.33/node_modules/y-protocols/awareness.js',
    isDynamicEntry: true,
    imports: ['_yjs.js'],
  },
};

const KB = 1000;
const SIZES: Sizes = {
  'assets/index.js': 1 * KB,
  'assets/impl.js': 30 * KB,
  'assets/impl.css': 2 * KB,
  'assets/dist.js': 100 * KB,
  'assets/tables.js': 15 * KB,
  'assets/collab.js': 10 * KB,
  'assets/note.js': 6 * KB,
  'assets/yjs.js': 40 * KB,
  'assets/awareness.js': 3 * KB,
};

const kbOf = (manifest: Manifest, sizes: Sizes, preset: string): number =>
  measure(manifest, sizes).find((row) => row.preset === preset)?.kb ?? Number.NaN;

describe('staticClosure', () => {
  it('follows static imports only and survives cycles', () => {
    expect([...staticClosure(MANIFEST, ['src/collab/index.ts'])].sort()).toEqual(
      ['src/collab/index.ts', 'src/react/RichTextEditorImpl.tsx', '_dist.js', '_yjs.js'].sort(),
    );
  });

  it('fails on a dangling import', () => {
    expect(() => staticClosure({ a: { file: 'a.js', imports: ['b'] } }, ['a'])).toThrow(
      /no chunk b/,
    );
  });
});

describe('chunksLoadedBy', () => {
  it('comment and draft: the entry, the implementation and what it imports', () => {
    for (const preset of ['comment', 'draft'] as const) {
      expect([...chunksLoadedBy(MANIFEST, preset)].sort()).toEqual(
        ['src/index.ts', 'src/react/RichTextEditorImpl.tsx', '_dist.js'].sort(),
      );
    }
  });

  it('description adds the tables chunk; note adds tables, collab, Yjs and awareness', () => {
    const description = chunksLoadedBy(MANIFEST, 'description');
    expect(description.has('src/schema/tables.ts')).toBe(true);
    expect(description.has('src/collab/index.ts')).toBe(false);
    const note = chunksLoadedBy(MANIFEST, 'note');
    expect(note.size).toBe(Object.keys(MANIFEST).length);
  });

  it('the picker and uploads chunk belongs to the note group alone', () => {
    for (const preset of ['comment', 'draft', 'description'] as const) {
      expect(chunksLoadedBy(MANIFEST, preset).has('src/react/note-chunk.ts')).toBe(false);
    }
    expect(chunksLoadedBy(MANIFEST, 'note').has('src/react/note-chunk.ts')).toBe(true);
  });

  it('a build without the note chunk is an error for note', () => {
    const rest = { ...MANIFEST };
    delete rest['src/react/note-chunk.ts'];
    const impl = rest['src/react/RichTextEditorImpl.tsx'] as Manifest[string];
    const broken: Manifest = {
      ...rest,
      'src/react/RichTextEditorImpl.tsx': {
        ...impl,
        dynamicImports: (impl.dynamicImports ?? []).filter(
          (key) => key !== 'src/react/note-chunk.ts',
        ),
      },
    };
    expect(() => measure(broken, SIZES)).toThrow(/note preset needs the note chunk/);
  });
});

describe('measure', () => {
  it('sums every chunk once, with the CSS', () => {
    const kb = Object.fromEntries(measure(MANIFEST, SIZES).map((row) => [row.preset, row.kb]));
    expect(kb).toEqual({
      comment: 1 + 30 + 2 + 100,
      draft: 1 + 30 + 2 + 100,
      description: 1 + 30 + 2 + 100 + 15,
      note: 1 + 30 + 2 + 100 + 15 + 10 + 40 + 3 + 6,
    });
  });

  it('a module moved into a chunk the preset loads still counts', () => {
    // The tables code now lives in the shared chunk that every preset loads.
    const merged: Manifest = {
      ...MANIFEST,
      'src/schema/tables.ts': {
        file: 'assets/tables.js',
        src: 'src/schema/tables.ts',
        isDynamicEntry: true,
        imports: ['_dist.js'],
      },
    };
    const sizes: Sizes = { ...SIZES, 'assets/dist.js': 115 * KB, 'assets/tables.js': 0 };
    expect(kbOf(merged, sizes, 'comment')).toBe(kbOf(MANIFEST, SIZES, 'comment') + 15);
    expect(kbOf(merged, sizes, 'description')).toBe(kbOf(MANIFEST, SIZES, 'description'));
    expect(kbOf(merged, sizes, 'note')).toBe(kbOf(MANIFEST, SIZES, 'note'));
  });

  it('a lazy import no group claims is an error, so it cannot escape the budget', () => {
    const extra: Manifest = {
      ...MANIFEST,
      'src/react/RichTextEditorImpl.tsx': {
        ...(MANIFEST['src/react/RichTextEditorImpl.tsx'] as Manifest[string]),
        dynamicImports: ['src/react/emoji.ts'],
      },
      'src/react/emoji.ts': {
        file: 'assets/emoji.js',
        src: 'src/react/emoji.ts',
        isDynamicEntry: true,
      },
    };
    expect(() => measure(extra, { ...SIZES, 'assets/emoji.js': 1 })).toThrow(/classify it/);
  });

  it('a preset whose lazy chunk vanished from the build is an error', () => {
    const rest = { ...MANIFEST };
    delete rest['src/schema/tables.ts'];
    const impl = rest['src/react/RichTextEditorImpl.tsx'] as Manifest[string];
    const broken: Manifest = {
      ...rest,
      'src/react/RichTextEditorImpl.tsx': {
        ...impl,
        dynamicImports: (impl.dynamicImports ?? []).filter((key) => key !== 'src/schema/tables.ts'),
      },
    };
    expect(() => measure(broken, SIZES)).toThrow(/description preset needs the tables chunk/);
  });
});

describe('the budget decision', () => {
  it('marks gated presets over the budget but never blocks (owner rule: no size gates)', () => {
    // description is comment plus 15 KB of tables: it crosses the line first
    const at = { ...SIZES, 'assets/dist.js': (BUDGET_KB - 48) * KB };
    expect(kbOf(MANIFEST, at, 'description')).toBe(BUDGET_KB);
    const over = { ...SIZES, 'assets/dist.js': (BUDGET_KB - 48) * KB + 1 };
    const rows = measure(MANIFEST, over);
    expect(rows.filter((row) => !row.ok).map((row) => row.preset)).toEqual(['description']);
    // the shared chunk grows past the line for every preset
    const huge = { ...SIZES, 'assets/dist.js': BUDGET_KB * KB };
    expect(measure(MANIFEST, huge).filter((row) => !row.ok)).toHaveLength(3);
  });

  it('only reports note: a large note does not fail the check', () => {
    const big = { ...SIZES, 'assets/yjs.js': 500 * KB };
    const rows = measure(MANIFEST, big);
    expect(rows.find((row) => row.preset === 'note')?.kb).toBeGreaterThan(BUDGET_KB);
  });

  it('prints one line per preset', () => {
    const out = table(measure(MANIFEST, SIZES));
    for (const preset of ['comment', 'draft', 'description', 'note']) expect(out).toContain(preset);
    expect(out).toContain('reported');
  });
});
