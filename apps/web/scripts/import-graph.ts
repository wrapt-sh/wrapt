import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';

/** The source import graph of `apps/web/src`, read with a small scanner (no build, no checker). */
export const srcRoot = join(import.meta.dirname, '..', 'src');

export interface Edge {
  /** The specifier as written. */
  spec: string;
  /** The file it resolves to inside `src`; `undefined` for a package or an unresolved path. */
  target: string | undefined;
  /** `import()` rather than `import ... from` / `export ... from`. */
  dynamic: boolean;
  /** The imported binding names of a static named import. */
  names: string[];
}

const STATIC =
  /(?:^|[\n;])\s*(import|export)\s+(type\s+)?([^;'"]*?)\s*from\s*'([^']+)'|(?:^|[\n;])\s*import\s+'([^']+)'/g;
const DYNAMIC = /\bimport\(\s*'([^']+)'\s*\)/g;

function resolveSpec(from: string, spec: string): string | undefined {
  let base: string;
  if (spec.startsWith('@/')) base = join(srcRoot, spec.slice(2));
  else if (spec.startsWith('.')) base = resolve(dirname(from), spec);
  else return undefined;
  for (const suffix of ['', '.ts', '.tsx', '/index.ts', '/index.tsx']) {
    const candidate = base + suffix;
    if (existsSync(candidate) && statSync(candidate).isFile()) return candidate;
  }
  return undefined;
}

/** The value imports of a file. `import type` and `export type` are erased and not edges. */
export function edgesOf(file: string): Edge[] {
  const source = readFileSync(file, 'utf8');
  const edges: Edge[] = [];
  for (const match of source.matchAll(STATIC)) {
    const spec = match[4] ?? match[5];
    if (spec === undefined || match[2] !== undefined) continue;
    const names = [...(match[3] ?? '').matchAll(/[A-Za-z_$][\w$]*/g)].map((m) => m[0]);
    edges.push({ spec, target: resolveSpec(file, spec), dynamic: false, names });
  }
  for (const match of source.matchAll(DYNAMIC)) {
    const spec = match[1];
    if (spec !== undefined) {
      edges.push({ spec, target: resolveSpec(file, spec), dynamic: true, names: [] });
    }
  }
  return edges;
}

export function sourceFiles(dir: string = srcRoot): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return sourceFiles(path);
    return /\.tsx?$/.test(entry.name) && !/\.(test|browser\.test|stories)\.tsx?$/.test(entry.name)
      ? [path]
      : [];
  });
}

/** Everything a root loads before it renders: the closure of its static imports. */
export function staticClosure(root: string): { files: Set<string>; packages: Set<string> } {
  const files = new Set<string>([root]);
  const packages = new Set<string>();
  const queue = [root];
  for (let file = queue.shift(); file !== undefined; file = queue.shift()) {
    for (const edge of edgesOf(file)) {
      if (edge.dynamic) continue;
      if (edge.target === undefined) {
        if (!edge.spec.startsWith('.') && !edge.spec.startsWith('@/')) packages.add(edge.spec);
      } else if (!files.has(edge.target)) {
        files.add(edge.target);
        queue.push(edge.target);
      }
    }
  }
  return { files, packages };
}

export const fromSrc = (file: string): string => relative(srcRoot, file).split('\\').join('/');
