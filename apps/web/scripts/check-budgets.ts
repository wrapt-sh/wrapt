import { appendFileSync, existsSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { brotliCompressSync, constants, gzipSync } from 'node:zlib';

/** One Vite manifest entry (build.manifest). */
export interface ManifestChunk {
  file: string;
  src?: string;
  name?: string;
  isEntry?: boolean;
  isDynamicEntry?: boolean;
  imports?: string[];
  dynamicImports?: string[];
  css?: string[];
  assets?: string[];
}
export type Manifest = Record<string, ManifestChunk>;

export interface Threshold {
  /** Warn above this many KB gzip. */
  budget: number;
  /** Fail above this many KB gzip; defaults to `budget`. */
  fail?: number;
}
export interface VendorBudget extends Threshold {
  name: string;
  /** Regular expression matched against a chunk's source key and file name. */
  pattern: string;
}
export interface FontBudget {
  /** Fail above this many KB of raw woff2. */
  budget: number;
  /** The number of preloaded font files `dist/index.html` must carry. */
  files: number;
}
/** A source file that must load lazily: `"src/x.tsx"`, or `{ file, budget }` to also cap its chunk (KB gzip). */
export type LazyEntry = string | { file: string; budget?: number };
/**
 * Nothing mock-related may reach production (plan D16): no chunk built from a listed source, no
 * chunk text containing a marker, no listed file in `dist`.
 */
export interface MustNotShip {
  /** Substrings of a source path (a manifest key or `src`), for example `src/mocks/`. */
  sources: string[];
  /** Substrings that must not appear in any built chunk's text. */
  markers?: string[];
  /** Paths relative to `dist` that must not exist. */
  files: string[];
}
export interface Budgets {
  initialJs: Threshold;
  css: Threshold;
  moduleRoute: Threshold;
  fonts: FontBudget;
  vendors: VendorBudget[];
  /** Files that must not be in the entry's static import closure (plan 4.11). */
  mustBeLazy?: LazyEntry[];
  mustNotShip?: MustNotShip;
}

/** Compressed sizes in bytes, keyed by file path as written in the manifest. */
export type Sizes = Record<string, { gzip: number; brotli: number }>;

export type Status = 'ok' | 'warn' | 'fail';
export interface Row {
  name: string;
  gzipKB: number;
  brotliKB: number;
  /** `undefined` for a row without a budget (a lazy file with no cap). */
  budget: number | undefined;
  fail: number | undefined;
  status: Status;
  /** Why the row failed, when the reason is not a size. */
  note?: string;
}

const KB = 1000;
const MODULE_ROUTE = /^src\/modules\/([^/]+)\/routes\//;
const HOME_KEY = 'src/routes/index.tsx';
const ENTRY_KEY = 'index.html';

/** `src/x.tsx?tsr-split=component` -> `src/x.tsx`. */
export function baseKey(key: string): string {
  const i = key.indexOf('?');
  return i === -1 ? key : key.slice(0, i);
}

/** Keys of every chunk reachable from `roots` through static `imports`. */
export function staticClosure(manifest: Manifest, roots: string[]): Set<string> {
  const seen = new Set<string>();
  const stack = [...roots];
  while (stack.length > 0) {
    const key = stack.pop();
    if (key === undefined || seen.has(key)) continue;
    const chunk = manifest[key];
    if (!chunk) continue;
    seen.add(key);
    stack.push(...(chunk.imports ?? []));
  }
  return seen;
}

function filesOf(
  manifest: Manifest,
  keys: Iterable<string>,
): { js: Set<string>; css: Set<string> } {
  const js = new Set<string>();
  const css = new Set<string>();
  for (const key of keys) {
    const chunk = manifest[key];
    if (!chunk) continue;
    js.add(chunk.file);
    for (const file of chunk.css ?? []) css.add(file);
  }
  return { js, css };
}

function sizeOf(sizes: Sizes, files: Iterable<string>): { gzip: number; brotli: number } {
  let gzip = 0;
  let brotli = 0;
  for (const file of files) {
    const size = sizes[file];
    if (!size) throw new Error(`No size for ${file}`);
    gzip += size.gzip;
    brotli += size.brotli;
  }
  return { gzip, brotli };
}

function makeRow(name: string, files: Set<string>, sizes: Sizes, threshold: Threshold): Row {
  const { gzip, brotli } = sizeOf(sizes, files);
  const gzipKB = gzip / KB;
  const fail = threshold.fail ?? threshold.budget;
  const status: Status = gzipKB > fail ? 'fail' : gzipKB > threshold.budget ? 'warn' : 'ok';
  return { name, gzipKB, brotliKB: brotli / KB, budget: threshold.budget, fail, status };
}

/** `href` of every `<link rel="preload" as="font">` in `html`. */
export function fontHrefs(html: string): string[] {
  const hrefs: string[] = [];
  for (const match of html.matchAll(/<link\s[^>]*>/g)) {
    const tag = match[0];
    if (!/\srel\s*=\s*["']?preload\b/.test(tag) || !/\sas\s*=\s*["']?font\b/.test(tag)) continue;
    const href = /\shref\s*=\s*["']([^"']+)["']/.exec(tag)?.[1];
    if (href !== undefined) hrefs.push(href);
  }
  return hrefs;
}

/**
 * The Vite `base` the build was made with: the part of the entry script's URL in `html` before the
 * entry file's manifest path (`/app/assets/index-x.js` for `assets/index-x.js` gives `/app/`).
 * Defaults to `/` when the entry script is not found.
 */
export function detectBase(html: string, manifest: Manifest): string {
  const entry = Object.values(manifest).find((chunk) => chunk.isEntry === true);
  if (entry === undefined) return '/';
  for (const match of html.matchAll(/\s(?:src|href)\s*=\s*["']([^"']+)["']/g)) {
    const url = match[1] ?? '';
    if (url.endsWith(entry.file)) return url.slice(0, url.length - entry.file.length) || '/';
  }
  return '/';
}

/** The path of a font `href` inside `dist`: `base` (or, failing that, leading slashes) removed. */
export function distPathOf(href: string, base: string): string {
  return href.startsWith(base) ? href.slice(base.length) : href.replace(/^\/+/, '');
}

/** The Fonts row: raw woff2 KB (already compressed) of the preloaded files; fails above budget or on a count mismatch. */
export function computeFontsRow(rawBytes: number[], fonts: FontBudget): Row {
  const kb = rawBytes.reduce((a, b) => a + b, 0) / KB;
  const status: Status = kb > fonts.budget || rawBytes.length !== fonts.files ? 'fail' : 'ok';
  return {
    name: 'Fonts',
    gzipKB: kb,
    brotliKB: kb,
    budget: fonts.budget,
    fail: fonts.budget,
    status,
  };
}

/** Initial JS, CSS, vendor and per-route-chunk rows (plan 4.6). */
export function computeRows(
  manifest: Manifest,
  budgets: Budgets,
  sizes: Sizes,
  { core = false }: { core?: boolean } = {},
): Row[] {
  const keys = Object.keys(manifest);

  // Initial: the index.html entry plus the Home route chunks (and their ?tsr-split keys).
  const initialRoots = keys.filter((k) => k === ENTRY_KEY || baseKey(k) === HOME_KEY);
  const initialKeys = staticClosure(manifest, initialRoots);
  const initial = filesOf(manifest, initialKeys);

  // Vendors: every chunk whose source key or file name matches the pattern.
  const vendorKeys = new Set<string>();
  const vendorRows: Row[] = budgets.vendors.map((vendor) => {
    const pattern = new RegExp(vendor.pattern);
    const matched = keys.filter(
      (k) => pattern.test(manifest[k]?.src ?? k) || pattern.test(manifest[k]?.file ?? ''),
    );
    matched.forEach((k) => vendorKeys.add(k));
    return makeRow(vendor.name, filesOf(manifest, matched).js, sizes, vendor);
  });

  // Per route chunk: for every source file under src/modules/<id>/routes/ (its ?tsr-split
  // variants grouped), the static closure minus the initial closure and vendor chunks.
  const routeRoots = new Map<string, string[]>();
  for (const key of keys) {
    const source = baseKey(manifest[key]?.src ?? key);
    const match = MODULE_ROUTE.exec(source);
    if (match === null) continue;
    const name = `Module ${match[1] ?? ''}: ${source.replace(/^src\/modules\/[^/]+\//, '')}`;
    routeRoots.set(name, [...(routeRoots.get(name) ?? []), key]);
  }
  const moduleRows = [...routeRoots.keys()].sort().map((name) => {
    const closure = [...staticClosure(manifest, routeRoots.get(name) ?? [])].filter(
      (k) => !initialKeys.has(k) && !vendorKeys.has(k),
    );
    const { js, css } = filesOf(manifest, closure);
    for (const file of initial.css) css.delete(file);
    return makeRow(name, new Set([...js, ...css]), sizes, budgets.moduleRoute);
  });

  // mustBeLazy: each listed source file's chunk stays out of the initial closure; a chunk with a
  // budget is measured as its own static closure minus the initial closure.
  // The build without plugins has no chunk for a file that only a plugin uses.
  const inBuild = (entry: LazyEntry) => {
    const file = typeof entry === 'string' ? entry : entry.file;
    return !core || keys.some((k) => baseKey(manifest[k]?.src ?? k) === file);
  };
  const lazyRows = (budgets.mustBeLazy ?? []).filter(inBuild).map((entry): Row => {
    const file = typeof entry === 'string' ? entry : entry.file;
    const cap = typeof entry === 'string' ? undefined : entry.budget;
    const name = `Lazy ${file}`;
    const chunkKeys = keys.filter((k) => baseKey(manifest[k]?.src ?? k) === file);
    const failRow = (note: string): Row => ({
      name,
      gzipKB: 0,
      brotliKB: 0,
      budget: cap,
      fail: cap,
      status: 'fail',
      note,
    });
    if (chunkKeys.length === 0) return failRow(`${file} has no chunk in the build manifest`);
    if (chunkKeys.some((k) => initialKeys.has(k))) {
      return failRow(`${file} is in the entry's static import closure (it must load lazily)`);
    }
    const closure = [...staticClosure(manifest, chunkKeys)].filter((k) => !initialKeys.has(k));
    const { js, css } = filesOf(manifest, closure);
    for (const f of initial.css) css.delete(f);
    const files = new Set([...js, ...css]);
    if (cap === undefined) {
      const { gzip, brotli } = sizeOf(sizes, files);
      return {
        name,
        gzipKB: gzip / KB,
        brotliKB: brotli / KB,
        budget: undefined,
        fail: undefined,
        status: 'ok',
      };
    }
    return makeRow(name, files, sizes, { budget: cap });
  });

  return [
    makeRow('Initial JS', initial.js, sizes, budgets.initialJs),
    makeRow('CSS', initial.css, sizes, budgets.css),
    ...vendorRows,
    ...moduleRows,
    ...lazyRows,
  ];
}

export interface ShipProbe {
  /** Text of a built chunk, by its manifest `file`; `undefined` skips the marker scan. */
  readChunk?: (file: string) => string | undefined;
  /** Whether a path relative to `dist` exists. */
  exists?: (path: string) => boolean;
}

/** What `mustNotShip` forbids and the build contains, one message per violation. */
export function findShippedMocks(
  manifest: Manifest,
  rule: MustNotShip,
  { readChunk, exists }: ShipProbe = {},
): string[] {
  const found: string[] = [];
  for (const [key, chunk] of Object.entries(manifest)) {
    const source = baseKey(chunk.src ?? key);
    const hit = rule.sources.find((s) => source.includes(s) || key.includes(s));
    if (hit !== undefined)
      found.push(`chunk ${chunk.file} is built from ${source} (contains "${hit}")`);
    const text = readChunk?.(chunk.file);
    if (text === undefined) continue;
    const marker = (rule.markers ?? []).find((m) => text.includes(m));
    if (marker !== undefined) found.push(`chunk ${chunk.file} contains "${marker}"`);
  }
  for (const file of rule.files) {
    if (exists?.(file) === true) found.push(`dist/${file} exists`);
  }
  return found;
}

/**
 * Size overruns are reported but never block (owner rule 2026-10-25: no bundle-size gates in CI).
 * Only structural failures block: a row with a `note`, such as a must-be-lazy file in the initial
 * closure, a listed file with no chunk, or code that must not ship.
 */
export function summarize(rows: Row[]): { rows: Row[]; exitCode: 0 | 1 } {
  return { rows, exitCode: rows.some((r) => r.status === 'fail' && r.note !== undefined) ? 1 : 0 };
}

const fmt = (n: number) => n.toFixed(1);
const fmtLimit = (n: number | undefined) => (n === undefined ? '-' : String(n));

export function renderMarkdown(rows: Row[]): string {
  const lines = [
    '| Row | gzip KB | brotli KB | budget | fail | status |',
    '|---|---:|---:|---:|---:|---|',
    ...rows.map(
      (r) =>
        `| ${r.name} | ${fmt(r.gzipKB)} | ${fmt(r.brotliKB)} | ${fmtLimit(r.budget)} | ${fmtLimit(r.fail)} | ${r.status} |`,
    ),
  ];
  return `${lines.join('\n')}\n`;
}

function renderText(rows: Row[]): string {
  const header = ['Row', 'gzip KB', 'brotli KB', 'budget', 'fail', 'status'];
  const body = rows.map((r) => [
    r.name,
    fmt(r.gzipKB),
    fmt(r.brotliKB),
    fmtLimit(r.budget),
    fmtLimit(r.fail),
    r.status,
  ]);
  const widths = header.map((h, i) => Math.max(h.length, ...body.map((b) => (b[i] ?? '').length)));
  const line = (cells: string[]) =>
    cells
      .map((c, i) => c.padEnd(widths[i] ?? 0))
      .join('  ')
      .trimEnd();
  return [line(header), ...body.map(line)].join('\n');
}

function readJson(file: string): unknown {
  return JSON.parse(readFileSync(file, 'utf8'));
}

function isThreshold(value: unknown): value is Threshold {
  if (typeof value !== 'object' || value === null) return false;
  const v = value as Record<string, unknown>;
  return typeof v.budget === 'number' && (v.fail === undefined || typeof v.fail === 'number');
}

function parseBudgets(value: unknown): Budgets {
  const v = (value ?? {}) as Record<string, unknown>;
  const vendors = v.vendors ?? [];
  const fonts = v.fonts as Record<string, unknown> | undefined;
  if (typeof fonts?.budget !== 'number' || typeof fonts.files !== 'number') {
    throw new Error('budgets.json needs fonts: { budget, files }');
  }
  if (!isThreshold(v.initialJs) || !isThreshold(v.css) || !isThreshold(v.moduleRoute)) {
    throw new Error('budgets.json needs initialJs, css and moduleRoute with a numeric budget');
  }
  if (
    !Array.isArray(vendors) ||
    !vendors.every((x) => isThreshold(x) && 'name' in x && 'pattern' in x)
  ) {
    throw new Error('budgets.json vendors must be { name, pattern, budget, fail? }[]');
  }
  const lazy = v.mustBeLazy ?? [];
  if (
    !Array.isArray(lazy) ||
    !lazy.every(
      (x) =>
        typeof x === 'string' ||
        (typeof x === 'object' &&
          x !== null &&
          typeof (x as Record<string, unknown>).file === 'string' &&
          ['number', 'undefined'].includes(typeof (x as Record<string, unknown>).budget)),
    )
  ) {
    throw new Error('budgets.json mustBeLazy must be (string | { file, budget? })[]');
  }
  const never = v.mustNotShip as Record<string, unknown> | undefined;
  if (
    never !== undefined &&
    !(
      Array.isArray(never.sources) &&
      Array.isArray(never.files) &&
      (never.markers === undefined || Array.isArray(never.markers))
    )
  ) {
    throw new Error(
      'budgets.json mustNotShip must be { sources: string[], files: string[], markers?: string[] }',
    );
  }
  return {
    ...(never === undefined ? {} : { mustNotShip: never as unknown as MustNotShip }),
    mustBeLazy: lazy as LazyEntry[],
    initialJs: v.initialJs,
    css: v.css,
    moduleRoute: v.moduleRoute,
    fonts: { budget: fonts.budget, files: fonts.files },
    vendors: vendors as VendorBudget[],
  };
}

/** Reads each referenced file from `distDir` and compresses it (gzip level 9 gates; brotli is reported). */
export function measure(manifest: Manifest, distDir: string): Sizes {
  const files = new Set<string>();
  for (const chunk of Object.values(manifest)) {
    files.add(chunk.file);
    (chunk.css ?? []).forEach((f) => files.add(f));
  }
  const sizes: Sizes = {};
  for (const file of files) {
    const data = readFileSync(join(distDir, file));
    sizes[file] = {
      gzip: gzipSync(data, { level: 9 }).length,
      brotli: brotliCompressSync(data, {
        params: { [constants.BROTLI_PARAM_QUALITY]: 11 },
      }).length,
    };
  }
  return sizes;
}

/**
 * CLI body. `root` holds budgets.json and the built app: `dist/`, or with `--core` the app without
 * plugins, `dist-core/`. Returns the exit code.
 */
export function main(
  args: string[],
  root: string,
  env: Record<string, string | undefined> = process.env,
  log: (line: string) => void = console.log,
): number {
  const core = args.includes('--core');
  const distDir = join(root, core ? 'dist-core' : 'dist');
  const manifestFile = join(distDir, '.vite', 'manifest.json');
  if (!existsSync(manifestFile)) {
    log(`budgets: ${manifestFile} not found; run the build first (build.manifest must be on)`);
    return 1;
  }
  const manifest = readJson(manifestFile) as Manifest;
  const budgets = parseBudgets(readJson(join(root, 'budgets.json')));
  const indexFile = join(distDir, 'index.html');
  if (!existsSync(indexFile)) {
    log(`budgets: ${indexFile} not found; run the build first`);
    return 1;
  }
  const hrefs = fontHrefs(readFileSync(indexFile, 'utf8'));
  const base = detectBase(readFileSync(indexFile, 'utf8'), manifest);
  const missingFonts: string[] = [];
  const fontBytes = hrefs.map((href) => {
    const file = join(distDir, distPathOf(href, base));
    if (!existsSync(file)) {
      missingFonts.push(href);
      return 0;
    }
    return readFileSync(file).length;
  });
  const fontsRow = computeFontsRow(fontBytes, budgets.fonts);
  const baseRows = computeRows(manifest, budgets, measure(manifest, distDir), { core });
  // Fonts go after CSS, before vendor and module rows.
  const cssAt = baseRows.findIndex((r) => r.name === 'CSS');
  const rows = [...baseRows.slice(0, cssAt + 1), fontsRow, ...baseRows.slice(cssAt + 1)];
  if (budgets.mustNotShip !== undefined) {
    const shipped = findShippedMocks(manifest, budgets.mustNotShip, {
      readChunk: (file) => {
        const path = join(distDir, file);
        return existsSync(path) && file.endsWith('.js') ? readFileSync(path, 'utf8') : undefined;
      },
      exists: (path) => existsSync(join(distDir, path)),
    });
    rows.push({
      name: 'Must not ship (mocks)',
      gzipKB: 0,
      brotliKB: 0,
      budget: undefined,
      fail: undefined,
      status: shipped.length > 0 ? 'fail' : 'ok',
      ...(shipped.length > 0 ? { note: shipped.join('; ') } : {}),
    });
  }
  const { exitCode: rowsExit } = summarize(rows);
  const fontCountMismatch = hrefs.length !== budgets.fonts.files;
  const exitCode = rowsExit === 1 || missingFonts.length > 0 || fontCountMismatch ? 1 : 0;
  for (const href of missingFonts) {
    log(`FAIL: Fonts: preloaded ${href} is missing from dist (base ${base})`);
  }
  if (fontCountMismatch) {
    log(
      `FAIL: Fonts: expected ${String(budgets.fonts.files)} preloaded font files in dist/index.html, found ${String(hrefs.length)}`,
    );
  }

  log(renderText(rows));
  for (const r of rows) {
    if (r.status === 'warn') {
      log(
        `warn: ${r.name} is ${fmt(r.gzipKB)} KB gzip, over its budget of ${fmtLimit(r.budget)} KB`,
      );
    } else if (r.status === 'fail' && r.name === 'Fonts') {
      if (r.fail !== undefined && r.gzipKB > r.fail) {
        log(
          `over limit (reported, not blocking): Fonts are ${fmt(r.gzipKB)} KB raw, over their limit of ${fmtLimit(r.fail)} KB`,
        );
      }
    } else if (r.status === 'fail' && r.note !== undefined) {
      log(`FAIL: ${r.name}: ${r.note}`);
    } else if (r.status === 'fail') {
      log(
        `over limit (reported, not blocking): ${r.name} is ${fmt(r.gzipKB)} KB gzip, over its limit of ${fmtLimit(r.fail)} KB`,
      );
    }
  }
  const summaryFile = env.GITHUB_STEP_SUMMARY;
  if (summaryFile) {
    const title = core ? 'Bundle budgets without plugins' : 'Bundle budgets';
    appendFileSync(summaryFile, `## ${title} (KB gzip)\n\n${renderMarkdown(rows)}\n`);
  }
  return exitCode;
}

if (import.meta.main) {
  process.exitCode = main(process.argv.slice(2), resolve(import.meta.dirname, '..'));
}
