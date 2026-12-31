import { createHash } from 'node:crypto';
import { existsSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

/** Bodies of every inline `<script>` (one without a `src` attribute). */
export function inlineScripts(html: string): string[] {
  const bodies: string[] = [];
  for (const match of html.matchAll(/<script((?:\s[^>]*)?)>([\s\S]*?)<\/script>/g)) {
    if (/\ssrc\s*=/.test(match[1] ?? '')) continue;
    bodies.push(match[2] ?? '');
  }
  return bodies;
}

/** Whether an inline block is the page's import map: the build writes it, so nobody records its hash. */
const isImportMap = (body: string): boolean => /^\s*\{\s*"imports"\s*:/.test(body);

/** A CSP script-src hash source for `body`, e.g. `'sha256-...'`. */
export function hashOf(body: string): string {
  return `'sha256-${createHash('sha256').update(body).digest('base64')}'`;
}

function recordedHashes(file: string): string[] {
  const parsed = JSON.parse(readFileSync(file, 'utf8')) as { 'script-src'?: unknown };
  const list = parsed['script-src'];
  if (!Array.isArray(list) || !list.every((x) => typeof x === 'string')) {
    throw new Error(`${file}: "script-src" must be an array of strings`);
  }
  return list;
}

/** The hashes in the policy that a build sends (`security-headers.json` in its folder). */
function sentHashes(file: string): string[] {
  const parsed = JSON.parse(readFileSync(file, 'utf8')) as {
    content_security_policy?: { 'script-src'?: unknown };
  };
  const list = parsed.content_security_policy?.['script-src'];
  if (!Array.isArray(list)) throw new Error(`${file}: no script-src`);
  return list.filter((x): x is string => typeof x === 'string' && x.startsWith("'sha256-"));
}

/**
 * CLI body. `root` holds index.html, csp.json and the built app: `dist/`, or the folder named after
 * `--dist`. Returns the exit code.
 */
export function main(
  args: string[],
  root: string,
  log: (line: string) => void = console.log,
): number {
  if (!args.includes('--check')) {
    log('usage: csp-hash.ts --check [--dist [folder]]');
    return 1;
  }
  const at = args.indexOf('--dist');
  const dist = at === -1 ? undefined : join(root, args[at + 1] ?? 'dist');
  const htmlFile = join(dist ?? root, 'index.html');
  const cspFile = join(root, 'csp.json');
  if (!existsSync(htmlFile)) {
    log(`csp: ${htmlFile} not found`);
    return 1;
  }
  const bodies = inlineScripts(readFileSync(htmlFile, 'utf8'));
  const actual = bodies.filter((body) => !isImportMap(body)).map(hashOf);
  const recorded = recordedHashes(cspFile);
  let failed = false;
  for (const hash of actual) {
    if (!recorded.includes(hash)) {
      log(`csp: inline script hash ${hash} is not in csp.json; record it there`);
      failed = true;
    }
  }
  for (const hash of recorded) {
    if (!actual.includes(hash)) {
      log(`csp: csp.json entry ${hash} is stale; no inline script has this hash`);
      failed = true;
    }
  }
  if (dist) {
    const headersFile = join(dist, 'security-headers.json');
    const sent = sentHashes(headersFile);
    const all = bodies.map(hashOf);
    for (const hash of all.filter((h) => !sent.includes(h))) {
      log(`csp: ${headersFile} does not allow the inline block ${hash}; a browser would refuse it`);
      failed = true;
    }
    for (const hash of sent.filter((h) => !all.includes(h))) {
      log(`csp: ${headersFile} allows ${hash}, and the page has no such block`);
      failed = true;
    }
  }
  if (!failed) log(`csp: ${String(actual.length)} inline script hash(es) match csp.json`);
  return failed ? 1 : 0;
}

if (import.meta.main) {
  process.exitCode = main(process.argv.slice(2), resolve(import.meta.dirname, '..'));
}
