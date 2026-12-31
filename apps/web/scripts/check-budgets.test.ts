import { randomBytes } from 'node:crypto';
import { mkdirSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
  type Budgets,
  type LazyEntry,
  type Manifest,
  type Sizes,
  baseKey,
  computeFontsRow,
  computeRows,
  findShippedMocks,
  fontHrefs,
  main,
  renderMarkdown,
  summarize,
} from './check-budgets.ts';

const KB = 1000;

/** A manifest shaped like Vite 8 + TanStack autoCodeSplitting output (?tsr-split keys). */
const manifest: Manifest = {
  'index.html': {
    file: 'assets/index.js',
    src: 'index.html',
    isEntry: true,
    imports: ['_shared.js'],
    css: ['assets/index.css'],
    dynamicImports: [
      'src/routes/index.tsx?tsr-split=component',
      'src/modules/tasks/routes/index.tsx?tsr-split=component',
      'src/modules/notes/routes/index.tsx?tsr-split=component',
      'src/modules/notes/routes/index.tsx?tsr-split=errorComponent',
    ],
  },
  '_shared.js': { file: 'assets/shared.js', name: 'shared' },
  '_vendor-charts.js': { file: 'assets/vendor-charts.js', name: 'vendor-charts' },
  '_module-shared.js': {
    file: 'assets/module-shared.js',
    name: 'module-shared',
    css: ['assets/module.css'],
  },
  'src/routes/index.tsx?tsr-split=component': {
    file: 'assets/home.js',
    src: 'src/routes/index.tsx?tsr-split=component',
    isDynamicEntry: true,
    imports: ['index.html', '_home-only.js'],
  },
  '_home-only.js': { file: 'assets/home-only.js' },
  'src/modules/tasks/routes/index.tsx?tsr-split=component': {
    file: 'assets/tasks.js',
    src: 'src/modules/tasks/routes/index.tsx?tsr-split=component',
    isDynamicEntry: true,
    imports: ['index.html', '_shared.js', '_module-shared.js', '_vendor-charts.js'],
  },
  'src/modules/notes/routes/index.tsx?tsr-split=component': {
    file: 'assets/notes.js',
    src: 'src/modules/notes/routes/index.tsx?tsr-split=component',
    isDynamicEntry: true,
    imports: ['index.html', '_module-shared.js'],
  },
  'src/modules/notes/routes/index.tsx?tsr-split=errorComponent': {
    file: 'assets/notes-error.js',
    src: 'src/modules/notes/routes/index.tsx?tsr-split=errorComponent',
    isDynamicEntry: true,
    imports: ['index.html'],
  },
};

const sizes = (bytes: Record<string, number>): Sizes =>
  Object.fromEntries(Object.entries(bytes).map(([f, n]) => [f, { gzip: n, brotli: n - 100 }]));

const baseSizes = sizes({
  'assets/index.js': 100 * KB,
  'assets/shared.js': 20 * KB,
  'assets/home.js': 5 * KB,
  'assets/home-only.js': 3 * KB,
  'assets/vendor-charts.js': 50 * KB,
  'assets/module-shared.js': 10 * KB,
  'assets/tasks.js': 30 * KB,
  'assets/notes.js': 12 * KB,
  'assets/notes-error.js': 1 * KB,
  'assets/index.css': 10 * KB,
  'assets/module.css': 2 * KB,
});

const budgets: Budgets = {
  initialJs: { budget: 200, fail: 230 },
  css: { budget: 40 },
  moduleRoute: { budget: 80 },
  fonts: { budget: 120, files: 2 },
  vendors: [],
};

const row = (rows: ReturnType<typeof computeRows>, name: string) => {
  const found = rows.find((r) => r.name === name);
  if (!found) throw new Error(`No row ${name}; have ${rows.map((r) => r.name).join(', ')}`);
  return found;
};

describe('baseKey', () => {
  it('strips the ?tsr-split query', () => {
    expect(baseKey('src/routes/index.tsx?tsr-split=component')).toBe('src/routes/index.tsx');
    expect(baseKey('index.html')).toBe('index.html');
  });
});

describe('fonts row', () => {
  const fonts = { budget: 120, files: 2 };

  it('sums raw sizes and passes under budget', () => {
    const row = computeFontsRow([73 * KB, 40 * KB], fonts);
    expect(row.name).toBe('Fonts');
    expect(row.gzipKB).toBeCloseTo(113, 5);
    expect(row.status).toBe('ok');
  });

  it('passes exactly at the budget', () => {
    expect(computeFontsRow([60 * KB, 60 * KB], fonts).status).toBe('ok');
  });

  it('fails over budget', () => {
    expect(computeFontsRow([80 * KB, 41 * KB], fonts).status).toBe('fail');
  });

  it('fails when the number of preloaded fonts differs from files', () => {
    expect(computeFontsRow([10 * KB], fonts).status).toBe('fail');
    expect(computeFontsRow([10 * KB, 10 * KB, 10 * KB], fonts).status).toBe('fail');
  });

  it('reads preload links for fonts from index.html and ignores other links', () => {
    const html = `<head>
      <link rel="preload" as="font" type="font/woff2" href="/assets/inter-1.woff2" crossorigin>
      <link crossorigin href="/assets/mono-2.woff2" as="font" rel="preload" type="font/woff2">
      <link rel="preload" as="script" href="/assets/x.js">
      <link rel="stylesheet" href="/assets/index.css">
    </head>`;
    expect(fontHrefs(html)).toEqual(['/assets/inter-1.woff2', '/assets/mono-2.woff2']);
  });
});

describe('computeRows', () => {
  it('counts the entry closure and the Home route chunks, not lazy module chunks', () => {
    const rows = computeRows(manifest, budgets, baseSizes);
    // index 100 + shared 20 + home 5 + home-only 3
    expect(row(rows, 'Initial JS').gzipKB).toBeCloseTo(128, 5);
  });

  it('counts CSS referenced by the initial closure only', () => {
    const rows = computeRows(manifest, budgets, baseSizes);
    expect(row(rows, 'CSS').gzipKB).toBeCloseTo(10, 5);
  });

  it('excludes chunks shared with the initial closure from a module row', () => {
    const rows = computeRows(manifest, budgets, baseSizes);
    // tasks 30 + module-shared 10 + module.css 2 + vendor-charts 50 (no vendor rows yet); shared.js is initial
    expect(row(rows, 'Module tasks: routes/index.tsx').gzipKB).toBeCloseTo(92, 5);
    // notes 12 + notes-error 1 + module-shared 10 + module.css 2
    expect(row(rows, 'Module notes: routes/index.tsx').gzipKB).toBeCloseTo(25, 5);
  });

  it('puts a vendor chunk on its own row and removes it from module rows', () => {
    const rows = computeRows(
      manifest,
      { ...budgets, vendors: [{ name: 'Charts kit', pattern: 'vendor-charts', budget: 60 }] },
      baseSizes,
    );
    expect(row(rows, 'Charts kit').gzipKB).toBeCloseTo(50, 5);
    expect(row(rows, 'Module tasks: routes/index.tsx').gzipKB).toBeCloseTo(42, 5);
    expect(row(rows, 'Initial JS').gzipKB).toBeCloseTo(128, 5);
  });

  it('reports brotli without gating on it', () => {
    const rows = computeRows(manifest, budgets, baseSizes);
    expect(row(rows, 'Initial JS').brotliKB).toBeCloseTo(128 - 0.4, 5);
  });

  it('merges the ?tsr-split keys of one source into one module', () => {
    const names = computeRows(manifest, budgets, baseSizes).map((r) => r.name);
    expect(names.filter((n) => n.startsWith('Module '))).toEqual([
      'Module notes: routes/index.tsx',
      'Module tasks: routes/index.tsx',
    ]);
  });

  describe('per route chunk', () => {
    const twoRoutes = (aKB: number, bKB: number) => {
      const m: Manifest = {
        'index.html': { file: 'assets/index.js', isEntry: true },
        'src/modules/tasks/routes/index.tsx?tsr-split=component': {
          file: 'assets/a.js',
          src: 'src/modules/tasks/routes/index.tsx?tsr-split=component',
          isDynamicEntry: true,
          imports: ['index.html'],
        },
        'src/modules/tasks/routes/$id.tsx?tsr-split=component': {
          file: 'assets/b.js',
          src: 'src/modules/tasks/routes/$id.tsx?tsr-split=component',
          isDynamicEntry: true,
          imports: ['index.html'],
        },
      };
      return computeRows(
        m,
        budgets,
        sizes({
          'assets/index.js': 10 * KB,
          'assets/a.js': aKB * KB,
          'assets/b.js': bKB * KB,
        }),
      );
    };

    it('gives two independent 45 KB route chunks one row each and passes', () => {
      const rows = twoRoutes(45, 45);
      const moduleRows = rows.filter((r) => r.name.startsWith('Module '));
      expect(moduleRows.map((r) => r.name)).toEqual([
        'Module tasks: routes/$id.tsx',
        'Module tasks: routes/index.tsx',
      ]);
      for (const r of moduleRows) expect(r.gzipKB).toBeCloseTo(45, 5);
      expect(summarize(rows).exitCode).toBe(0);
    });

    it('reports a single 85 KB route chunk over its limit without blocking', () => {
      const result = summarize(twoRoutes(85, 1));
      expect(result.rows.some((r) => r.name.startsWith('Module ') && r.status === 'fail')).toBe(
        true,
      );
      expect(result.exitCode).toBe(0);
    });
  });
});

describe('mustBeLazy', () => {
  const lazyManifest: Manifest = {
    'index.html': {
      file: 'assets/index.js',
      src: 'index.html',
      isEntry: true,
      imports: ['_shared.js'],
      css: ['assets/index.css'],
      dynamicImports: [
        'src/shell/palette/Palette.tsx',
        'src/shell/peek/PeekDrawer.tsx',
        'src/shell/mocks/fixtures.ts',
      ],
    },
    '_shared.js': { file: 'assets/shared.js' },
    '_palette-only.js': { file: 'assets/palette-only.js', css: ['assets/palette.css'] },
    'src/shell/palette/Palette.tsx': {
      file: 'assets/palette.js',
      src: 'src/shell/palette/Palette.tsx',
      isDynamicEntry: true,
      imports: ['index.html', '_shared.js', '_palette-only.js'],
    },
    'src/shell/peek/PeekDrawer.tsx': {
      file: 'assets/peek.js',
      src: 'src/shell/peek/PeekDrawer.tsx',
      isDynamicEntry: true,
      imports: ['index.html'],
    },
    'src/shell/mocks/fixtures.ts': {
      file: 'assets/fixtures.js',
      src: 'src/shell/mocks/fixtures.ts',
      isDynamicEntry: true,
      imports: ['index.html'],
    },
  };
  const lazySizes = sizes({
    'assets/index.js': 100 * KB,
    'assets/index.css': 10 * KB,
    'assets/shared.js': 20 * KB,
    'assets/palette.js': 12 * KB,
    'assets/palette-only.js': 20 * KB,
    'assets/palette.css': 3 * KB,
    'assets/peek.js': 4 * KB,
    'assets/fixtures.js': 2 * KB,
  });
  const withLazy = (mustBeLazy: LazyEntry[]): Budgets => ({ ...budgets, mustBeLazy });
  const lazyRows = (b: Budgets, m: Manifest = lazyManifest) =>
    computeRows(m, b, lazySizes).filter((r) => r.name.startsWith('Lazy '));

  it('passes a lazy file and measures its closure minus the initial closure', () => {
    const rows = lazyRows(
      withLazy([
        { file: 'src/shell/palette/Palette.tsx', budget: 40 },
        'src/shell/peek/PeekDrawer.tsx',
      ]),
    );
    expect(rows.map((r) => r.name)).toEqual([
      'Lazy src/shell/palette/Palette.tsx',
      'Lazy src/shell/peek/PeekDrawer.tsx',
    ]);
    // palette 12 + palette-only 20 + palette.css 3; index and shared are initial
    expect(rows[0]?.gzipKB).toBeCloseTo(35, 5);
    expect(rows[0]?.budget).toBe(40);
    expect(rows[0]?.status).toBe('ok');
    expect(rows[1]?.gzipKB).toBeCloseTo(4, 5);
    expect(rows[1]?.status).toBe('ok');
    expect(summarize(rows).exitCode).toBe(0);
  });

  it('reports a lazy chunk over its budget without blocking', () => {
    const rows = lazyRows(withLazy([{ file: 'src/shell/palette/Palette.tsx', budget: 34 }]));
    expect(rows[0]?.status).toBe('fail');
    expect(summarize(rows).exitCode).toBe(0);
  });

  it('passes a lazy chunk exactly at its budget', () => {
    const rows = lazyRows(withLazy([{ file: 'src/shell/palette/Palette.tsx', budget: 35 }]));
    expect(rows[0]?.status).toBe('ok');
  });

  it('fails a listed file whose chunk is in the entry static closure', () => {
    const m: Manifest = {
      ...lazyManifest,
      'index.html': {
        ...(lazyManifest['index.html'] as NonNullable<Manifest[string]>),
        imports: ['_shared.js', 'src/shell/peek/PeekDrawer.tsx'],
      },
    };
    const rows = lazyRows(withLazy(['src/shell/peek/PeekDrawer.tsx']), m);
    expect(rows[0]?.status).toBe('fail');
    expect(rows[0]?.note).toMatch(/initial|static/i);
    expect(summarize(rows).exitCode).toBe(1);
  });

  it('fails a listed file that is pulled in through another initial chunk', () => {
    const m: Manifest = {
      ...lazyManifest,
      '_shared.js': { file: 'assets/shared.js', imports: ['src/shell/mocks/fixtures.ts'] },
    };
    const rows = lazyRows(withLazy(['src/shell/mocks/fixtures.ts']), m);
    expect(rows[0]?.status).toBe('fail');
  });

  it('lists the two sign-in page entry points in the real budgets.json', () => {
    const real = JSON.parse(
      readFileSync(join(import.meta.dirname, '..', 'budgets.json'), 'utf8'),
    ) as { mustBeLazy: LazyEntry[] };
    const files = real.mustBeLazy.map((entry) => (typeof entry === 'string' ? entry : entry.file));
    expect(files).toContain('src/shell/onboarding/public/PublicApp.tsx');
    expect(files).toContain('src/shell/onboarding/public/PasskeyConfirmPage.tsx');
  });

  it('fails the sign-in page entry points when the entry statically imports them again', () => {
    const publicApp = 'src/shell/onboarding/public/PublicApp.tsx';
    const m: Manifest = {
      ...lazyManifest,
      'index.html': {
        ...(lazyManifest['index.html'] as NonNullable<Manifest[string]>),
        imports: ['_shared.js', publicApp],
      },
      [publicApp]: {
        file: 'assets/peek.js',
        src: publicApp,
        isDynamicEntry: true,
        imports: ['index.html'],
      },
    };
    const rows = lazyRows(withLazy([publicApp]), m);
    expect(rows[0]?.status).toBe('fail');
    expect(summarize(rows).exitCode).toBe(1);
  });

  it('fails a listed file with no chunk at all', () => {
    const rows = lazyRows(withLazy(['src/shell/keyboard/HelpSheet.tsx']));
    expect(rows[0]?.name).toBe('Lazy src/shell/keyboard/HelpSheet.tsx');
    expect(rows[0]?.status).toBe('fail');
    expect(rows[0]?.note).toMatch(/no chunk/i);
    expect(summarize(rows).exitCode).toBe(1);
  });

  it('adds no rows when mustBeLazy is absent', () => {
    expect(lazyRows(budgets)).toEqual([]);
  });

  it('prints the rows and exits 1 on a violation through the CLI', () => {
    const root = mkdtempSync(join(tmpdir(), 'budgets-lazy-'));
    try {
      const put = (rel: string, data: string | Buffer) => {
        mkdirSync(dirname(join(root, rel)), { recursive: true });
        writeFileSync(join(root, rel), data);
      };
      put(
        'budgets.json',
        JSON.stringify({
          ...budgets,
          mustBeLazy: [{ file: 'src/shell/palette/Palette.tsx', budget: 40 }, 'src/shell/gone.tsx'],
        }),
      );
      put('dist/.vite/manifest.json', JSON.stringify(lazyManifest));
      for (const [file, { gzip }] of Object.entries(lazySizes)) {
        put(`dist/${file}`, randomBytes(Math.round(gzip / 10)));
      }
      put('dist/assets/a.woff2', randomBytes(10 * KB));
      put('dist/assets/b.woff2', randomBytes(10 * KB));
      put(
        'dist/index.html',
        `<link rel="preload" as="font" href="/assets/a.woff2"><link rel="preload" as="font" href="/assets/b.woff2">`,
      );
      const lines: string[] = [];
      const summary = join(root, 'summary.md');
      const code = main([], root, { GITHUB_STEP_SUMMARY: summary }, (l) => lines.push(l));
      const out = lines.join('\n');
      expect(code).toBe(1);
      expect(out).toContain('Lazy src/shell/palette/Palette.tsx');
      expect(out).toMatch(/FAIL: .*src\/shell\/gone\.tsx.*no chunk/i);
      expect(readFileSync(summary, 'utf8')).toContain('| Lazy src/shell/palette/Palette.tsx |');
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  });
});

describe('mustNotShip (plan D16)', () => {
  const rule = {
    sources: ['src/mocks/', 'node_modules/msw/'],
    markers: ['mockServiceWorker'],
    files: ['mockServiceWorker.js'],
  };
  const clean: Manifest = {
    'index.html': { file: 'assets/index.js', src: 'index.html', isEntry: true },
    'src/shell/mocks/fixtures.ts': {
      file: 'assets/fixtures.js',
      src: 'src/shell/mocks/fixtures.ts',
    },
  };

  it('passes a build with no mock chunk, marker or worker file', () => {
    expect(
      findShippedMocks(clean, rule, { readChunk: () => 'console.log(1)', exists: () => false }),
    ).toEqual([]);
  });

  it('fails a chunk built from src/mocks/', () => {
    const manifest: Manifest = {
      ...clean,
      'src/mocks/browser.ts': { file: 'assets/browser.js', src: 'src/mocks/browser.ts' },
    };
    expect(findShippedMocks(manifest, rule)).toEqual([
      expect.stringContaining('assets/browser.js is built from src/mocks/browser.ts'),
    ]);
  });

  it('fails a chunk from node_modules/msw', () => {
    const manifest: Manifest = {
      ...clean,
      '../../node_modules/msw/lib/browser/index.js': { file: 'assets/msw.js' },
    };
    expect(findShippedMocks(manifest, rule)).toHaveLength(1);
  });

  it('fails a chunk whose text carries a marker', () => {
    const found = findShippedMocks(clean, rule, {
      readChunk: (file) =>
        file === 'assets/index.js' ? 'navigator.serviceWorker("/mockServiceWorker.js")' : '',
    });
    expect(found).toEqual(['chunk assets/index.js contains "mockServiceWorker"']);
  });

  it('fails when dist/mockServiceWorker.js exists', () => {
    expect(findShippedMocks(clean, rule, { exists: (p) => p === 'mockServiceWorker.js' })).toEqual([
      'dist/mockServiceWorker.js exists',
    ]);
  });
});

describe('summarize', () => {
  const rowsWith = (initialKB: number, cssKB: number, moduleKB: number, b: Budgets = budgets) =>
    computeRows(
      manifest,
      b,
      sizes({
        ...Object.fromEntries(Object.keys(baseSizes).map((f) => [f, 0])),
        'assets/index.js': initialKB * KB,
        'assets/index.css': cssKB * KB,
        'assets/tasks.js': moduleKB * KB,
      }),
    );

  it('passes under budget', () => {
    const result = summarize(rowsWith(150, 20, 40));
    expect(result.exitCode).toBe(0);
    expect(result.rows.every((r) => r.status === 'ok')).toBe(true);
  });

  it('warns between budget and fail and still exits 0', () => {
    const result = summarize(rowsWith(210, 20, 40));
    expect(result.exitCode).toBe(0);
    expect(row(result.rows, 'Initial JS').status).toBe('warn');
  });

  it('reports above fail without blocking (owner rule: no size gates)', () => {
    const result = summarize(rowsWith(231, 20, 40));
    expect(result.exitCode).toBe(0);
    expect(row(result.rows, 'Initial JS').status).toBe('fail');
  });

  it('is ok exactly at the budget', () => {
    expect(summarize(rowsWith(200, 40, 80)).exitCode).toBe(0);
    expect(row(summarize(rowsWith(200, 40, 80)).rows, 'Initial JS').status).toBe('ok');
  });

  it('defaults fail to budget: CSS of 41 KB with no fail is reported as fail but does not block', () => {
    const result = summarize(rowsWith(100, 41, 40));
    expect(row(result.rows, 'CSS').fail).toBe(40);
    expect(row(result.rows, 'CSS').status).toBe('fail');
    expect(result.exitCode).toBe(0);
  });

  it('reports a module route above 80 KB without blocking', () => {
    expect(summarize(rowsWith(100, 10, 81)).exitCode).toBe(0);
  });

  it('renders a Markdown table with every row', () => {
    const md = renderMarkdown(summarize(rowsWith(210, 20, 40)).rows);
    expect(md).toContain('| Row | gzip KB | brotli KB | budget | fail | status |');
    expect(md).toContain('| Initial JS |');
    expect(md).toContain('warn');
  });
});

describe('main (CLI)', () => {
  let root: string;
  const write = (rel: string, data: string | Buffer) => {
    mkdirSync(dirname(join(root, rel)), { recursive: true });
    writeFileSync(join(root, rel), data);
  };
  const setup = (
    chunkKB: { index: number; css: number },
    b: Budgets = budgets,
    fontKB: [number, number] = [70, 40],
  ) => {
    write('budgets.json', JSON.stringify(b));
    write(
      'dist/.vite/manifest.json',
      JSON.stringify({
        'index.html': {
          file: 'assets/index.js',
          isEntry: true,
          css: ['assets/index.css'],
          dynamicImports: ['src/modules/tasks/routes/index.tsx?tsr-split=component'],
        },
        'src/modules/tasks/routes/index.tsx?tsr-split=component': {
          file: 'assets/tasks.js',
          src: 'src/modules/tasks/routes/index.tsx?tsr-split=component',
          isDynamicEntry: true,
          imports: ['index.html'],
        },
      }),
    );
    // Random bytes do not compress, so gzip size is close to the raw size.
    write('dist/assets/index.js', randomBytes(chunkKB.index * KB));
    write('dist/assets/index.css', randomBytes(chunkKB.css * KB));
    write('dist/assets/tasks.js', randomBytes(5 * KB));
    write('dist/assets/inter.woff2', randomBytes(fontKB[0] * KB));
    write('dist/assets/mono.woff2', randomBytes(fontKB[1] * KB));
    write(
      'dist/index.html',
      `<html><head>
        <link rel="preload" as="font" type="font/woff2" href="/assets/inter.woff2" crossorigin>
        <link rel="preload" as="font" type="font/woff2" href="/assets/mono.woff2" crossorigin>
      </head></html>`,
    );
  };
  const run = (env: Record<string, string> = {}, args: string[] = []) => {
    const lines: string[] = [];
    const code = main(args, root, env, (line) => lines.push(line));
    return { code, out: lines.join('\n') };
  };

  beforeEach(() => {
    root = mkdtempSync(join(tmpdir(), 'budgets-'));
  });
  afterEach(() => {
    rmSync(root, { recursive: true, force: true });
  });

  it('prints a table and exits 0 under budget', () => {
    setup({ index: 60, css: 5 });
    const { code, out } = run();
    expect(code).toBe(0);
    expect(out).toContain('Initial JS');
    expect(out).toContain('Module tasks');
  });

  it('exits 0 above fail and reports the overrun (owner rule: no size gates)', () => {
    setup({ index: 60, css: 5 }, { ...budgets, initialJs: { budget: 20, fail: 30 } });
    const { code, out } = run();
    expect(code).toBe(0);
    expect(out).toMatch(/over limit \(reported, not blocking\): Initial JS/);
  });

  it('exits 0 and warns between budget and fail', () => {
    setup({ index: 60, css: 5 }, { ...budgets, initialJs: { budget: 20, fail: 100 } });
    const { code, out } = run();
    expect(code).toBe(0);
    expect(out).toMatch(/warn/i);
  });

  it('appends a Markdown table to GITHUB_STEP_SUMMARY when set', () => {
    setup({ index: 60, css: 5 });
    const summary = join(root, 'summary.md');
    writeFileSync(summary, '# Existing\n');
    run({ GITHUB_STEP_SUMMARY: summary });
    const text = readFileSync(summary, 'utf8');
    expect(text.startsWith('# Existing\n')).toBe(true);
    expect(text).toContain('| Initial JS |');
  });

  it('does not write a summary when GITHUB_STEP_SUMMARY is unset', () => {
    setup({ index: 60, css: 5 });
    run();
    expect(() => readFileSync(join(root, 'summary.md'))).toThrow();
  });

  it('prints the Fonts row and exits 0 under the fonts budget', () => {
    setup({ index: 60, css: 5 });
    const { code, out } = run();
    expect(code).toBe(0);
    expect(out).toContain('Fonts');
  });

  it('exits 0 and reports fonts over budget', () => {
    setup({ index: 60, css: 5 }, budgets, [90, 40]);
    const { code, out } = run();
    expect(code).toBe(0);
    expect(out).toMatch(/over limit \(reported, not blocking\): Fonts/);
  });

  it('--core reads dist-core, where a file that only a plugin uses has no chunk', () => {
    setup({ index: 60, css: 5 }, { ...budgets, mustBeLazy: ['src/modules/notes/Body.tsx'] });
    expect(run().out).toMatch(/FAIL: .*Body\.tsx has no chunk/);
    expect(run({}, ['--core']).out).toContain('dist-core');
    renameSync(join(root, 'dist'), join(root, 'dist-core'));
    const { code, out } = run({}, ['--core']);
    expect(code).toBe(0);
    expect(out).not.toContain('Body.tsx');
  });

  it('exits 1 when the preload count differs from files', () => {
    setup({ index: 60, css: 5 }, { ...budgets, fonts: { budget: 120, files: 3 } });
    const { code, out } = run();
    expect(code).toBe(1);
    expect(out).toMatch(/3 preloaded font/);
  });

  it('exits 1 when a preloaded font file is missing from dist', () => {
    setup({ index: 60, css: 5 });
    rmSync(join(root, 'dist/assets/mono.woff2'));
    const { code, out } = run();
    expect(code).toBe(1);
    expect(out).toMatch(/FAIL: .*mono\.woff2.*(missing|not found)/i);
  });

  it('resolves font hrefs under a non-root Vite base (taken from the entry script URL)', () => {
    setup({ index: 60, css: 5 });
    write(
      'dist/index.html',
      `<html><head>
        <script type="module" crossorigin src="/app/assets/index.js"></script>
        <link rel="preload" as="font" type="font/woff2" href="/app/assets/inter.woff2" crossorigin>
        <link rel="preload" as="font" type="font/woff2" href="/app/assets/mono.woff2" crossorigin>
      </head></html>`,
    );
    const { code, out } = run();
    expect(out).not.toMatch(/FAIL/);
    expect(code).toBe(0);
    expect(out).toMatch(/Fonts\s+110\.0/);
  });

  it('exits 1 through the CLI when a mock chunk shipped, and 0 without one', () => {
    const never = {
      sources: ['src/mocks/'],
      markers: ['mockServiceWorker'],
      files: ['mockServiceWorker.js'],
    };
    setup({ index: 60, css: 5 }, { ...budgets, mustNotShip: never });
    expect(run().code).toBe(0);
    write('dist/mockServiceWorker.js', '// worker');
    const { code, out } = run();
    expect(code).toBe(1);
    expect(out).toContain('FAIL: Must not ship (mocks): dist/mockServiceWorker.js exists');
  });

  it('exits 1 when dist/index.html is missing', () => {
    setup({ index: 60, css: 5 });
    rmSync(join(root, 'dist', 'index.html'));
    expect(run().code).toBe(1);
  });

  it('exits 1 with a clear message when the manifest is missing', () => {
    write('budgets.json', JSON.stringify(budgets));
    const { code, out } = run();
    expect(code).toBe(1);
    expect(out).toMatch(/manifest/i);
  });
});
