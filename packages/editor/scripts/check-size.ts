import { readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gzipSync } from 'node:zlib';

/**
 * The per-preset size check (plan 4.7, D7). It builds the light entry `src/index.ts` with Vite and,
 * from the build manifest, adds up everything a preset loads before the editor is usable: the
 * entry and its static imports, the implementation chunk and its static imports, and the lazy
 * chunks the preset needs (`tables`, `collab`, Yjs, `note`: the `[[` picker and uploads). Each chunk counts once, and a module moved
 * from one chunk into another the preset loads still counts, so splitting never lowers a total.
 * `comment`, `draft` and `description` must stay at or under 180 KB gzip (ADR-0027, ADR-0020);
 * `note` is reported only. React and `@wrapt/ui` are external: the app's initial bundle has them.
 */

/** One Vite manifest entry (`build.manifest`). */
export type ManifestChunk = {
  file: string;
  name?: string;
  src?: string;
  isEntry?: boolean;
  isDynamicEntry?: boolean;
  imports?: string[];
  dynamicImports?: string[];
  css?: string[];
};
export type Manifest = Record<string, ManifestChunk>;

export const PRESETS = ['comment', 'draft', 'description', 'note'] as const;
export type Preset = (typeof PRESETS)[number];

/** The budget in KB (1 KB = 1000 bytes, as `apps/web/scripts/check-budgets.ts`), gzip. */
export const BUDGET_KB = 180;
/** Presets that fail the check above the budget; the others are reported. */
export const GATED: readonly Preset[] = ['comment', 'draft', 'description'];

type Group = 'tables' | 'collab' | 'note';

/**
 * The lazy groups a preset loads (plan D7): `tables` for tables, `collab` for the Yjs binding,
 * `note` for the `[[` picker and uploads (WK2b B4).
 */
const GROUPS_OF: Record<Preset, readonly Group[]> = {
  comment: [],
  draft: [],
  description: ['tables'],
  note: ['tables', 'collab', 'note'],
};

/** What identifies a lazily loaded chunk: its source path, or its name when it is a shared chunk. */
const GROUP_PATTERNS: Record<Group, RegExp[]> = {
  tables: [/^src\/schema\/tables\.ts$/],
  note: [/^src\/react\/note-chunk\.ts$/],
  collab: [
    /^src\/collab\/index\.ts$/,
    /\/node_modules\/(?:\.pnpm\/[^/]+\/node_modules\/)?y-protocols\//,
    /\/node_modules\/(?:\.pnpm\/[^/]+\/node_modules\/)?yjs\//,
    /^yjs$/,
  ],
};

const identity = (chunk: ManifestChunk): string => chunk.src ?? chunk.name ?? chunk.file;

export function groupOf(chunk: ManifestChunk): Group | undefined {
  const id = identity(chunk);
  for (const group of ['tables', 'collab', 'note'] as const) {
    if (GROUP_PATTERNS[group].some((pattern) => pattern.test(id))) return group;
  }
  return undefined;
}

/** Keys of every chunk reachable from `roots` through static `imports`. */
export function staticClosure(manifest: Manifest, roots: readonly string[]): Set<string> {
  const seen = new Set<string>();
  const stack = [...roots];
  while (stack.length > 0) {
    const key = stack.pop();
    if (key === undefined || seen.has(key)) continue;
    const chunk = manifest[key];
    if (chunk === undefined) throw new Error(`manifest has no chunk ${key}`);
    seen.add(key);
    stack.push(...(chunk.imports ?? []));
  }
  return seen;
}

export const ENTRY_SRC = 'src/index.ts';
export const IMPL_SRC = 'src/react/RichTextEditorImpl.tsx';

const keyOfSrc = (manifest: Manifest, src: string): string => {
  const found = Object.entries(manifest).find(([, chunk]) => chunk.src === src);
  if (found === undefined) throw new Error(`manifest has no chunk built from ${src}`);
  return found[0];
};

/**
 * The chunk keys a preset loads before the editor is usable. Throws when the implementation
 * chunk is not a dynamic import of the entry, when a chunk the implementation loads lazily
 * belongs to no group (a new lazy import must be classified, or it would escape the budget), and
 * when a group the preset needs is missing.
 */
export function chunksLoadedBy(manifest: Manifest, preset: Preset): Set<string> {
  const entry = keyOfSrc(manifest, ENTRY_SRC);
  const impl = keyOfSrc(manifest, IMPL_SRC);
  if (!(manifest[entry]?.dynamicImports ?? []).includes(impl)) {
    throw new Error(`${IMPL_SRC} is not a dynamic import of ${ENTRY_SRC}`);
  }
  const loaded = staticClosure(manifest, [entry, impl]);
  const wanted = new Set(GROUPS_OF[preset]);
  const found = new Set<string>();
  // Dynamic imports of anything loaded; a group's closure may itself load more lazily.
  for (let queue = [...loaded]; queue.length > 0;) {
    const key = queue.pop() as string;
    for (const dynamic of manifest[key]?.dynamicImports ?? []) {
      const target = manifest[dynamic];
      if (target === undefined) throw new Error(`manifest has no chunk ${dynamic}`);
      const group = groupOf(target);
      if (loaded.has(dynamic)) {
        // Already counted (the implementation, or a chunk a bundler made static).
        if (group !== undefined && wanted.has(group)) found.add(group);
        continue;
      }
      if (group === undefined) {
        throw new Error(
          `${key} imports ${identity(target)} lazily and no preset group claims it; classify it in scripts/check-size.ts`,
        );
      }
      if (!wanted.has(group)) continue;
      found.add(group);
      for (const reached of staticClosure(manifest, [dynamic])) {
        if (!loaded.has(reached)) {
          loaded.add(reached);
          queue.push(reached);
        }
      }
    }
  }
  for (const group of wanted) {
    if (!found.has(group))
      throw new Error(`the ${preset} preset needs the ${group} chunk, but the build has none`);
  }
  return loaded;
}

export type Row = {
  preset: Preset;
  chunks: number;
  js: number;
  css: number;
  kb: number;
  gated: boolean;
  ok: boolean;
};

/** Sizes in bytes (gzip), by manifest file path. */
export type Sizes = Record<string, number>;

export function measure(manifest: Manifest, sizes: Sizes): Row[] {
  return PRESETS.map((preset) => {
    const keys = chunksLoadedBy(manifest, preset);
    const files = new Set<string>();
    const cssFiles = new Set<string>();
    for (const key of keys) {
      const chunk = manifest[key] as ManifestChunk;
      files.add(chunk.file);
      for (const css of chunk.css ?? []) cssFiles.add(css);
    }
    const bytes = (set: Set<string>): number =>
      [...set].reduce((sum, file) => {
        const size = sizes[file];
        if (size === undefined) throw new Error(`no size for ${file}`);
        return sum + size;
      }, 0);
    const js = bytes(files);
    const css = bytes(cssFiles);
    const kb = (js + css) / 1000;
    const gated = GATED.includes(preset);
    return { preset, chunks: files.size, js, css, kb, gated, ok: !gated || kb <= BUDGET_KB };
  });
}

export function table(rows: readonly Row[]): string {
  const lines = ['preset       chunks   js KB  css KB  total KB  budget'];
  for (const row of rows) {
    lines.push(
      [
        row.preset.padEnd(12),
        String(row.chunks).padStart(6),
        (row.js / 1000).toFixed(1).padStart(8),
        (row.css / 1000).toFixed(1).padStart(7),
        row.kb.toFixed(1).padStart(9),
        `  ${row.gated ? `${String(BUDGET_KB)} ${row.ok ? 'ok' : 'OVER'}` : 'reported'}`,
      ].join(' '),
    );
  }
  return lines.join('\n');
}

async function main(): Promise<void> {
  const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
  const outDir = join(root, 'dist', 'size');
  const { build } = await import('vite');
  await build({
    configFile: false,
    root,
    logLevel: 'error',
    define: { 'process.env.NODE_ENV': '"production"' },
    build: {
      outDir,
      emptyOutDir: true,
      manifest: true,
      cssCodeSplit: true,
      // Not `build.lib`: library mode keeps whitespace in ES output, and the budget is about
      // what an application ships, which is minified.
      minify: true,
      rolldownOptions: {
        input: ENTRY_SRC,
        external: [
          'react',
          'react-dom',
          'react/jsx-runtime',
          'react-dom/client',
          /^@wrapt\/ui(\/|$)/,
        ],
      },
    },
  });
  const manifest = JSON.parse(
    readFileSync(join(outDir, '.vite', 'manifest.json'), 'utf8'),
  ) as Manifest;
  const sizes: Sizes = {};
  for (const chunk of Object.values(manifest)) {
    for (const file of [chunk.file, ...(chunk.css ?? [])]) {
      sizes[file] ??= gzipSync(readFileSync(join(outDir, file)), { level: 9 }).length;
    }
  }
  const rows = measure(manifest, sizes);
  console.log(table(rows));
  const over = rows.filter((row) => !row.ok);
  if (over.length > 0) {
    console.error(
      `\nOver the ${String(BUDGET_KB)} KB gzip budget (reported, not blocking): ${over.map((row) => row.preset).join(', ')} (ADR-0027, ADR-0020).`,
    );
  }
  // Size overruns are reported, never blocking (owner rule 2026-10-25: no size gates in tests or
  // CI); structural errors thrown by `chunksLoadedBy` still exit 1 through `main().catch`.
}

if (import.meta.main) {
  main().catch((error: unknown) => {
    console.error(error);
    process.exitCode = 1;
  });
}
