import { existsSync, readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

/** One line written by vite-proxy-errors.ts when a proxied WebSocket connection closed after an error. */
export interface ProxyRecord {
  verdict: 'teardown' | 'error';
  reason?: string;
  url?: string;
  errors?: { leg: 'backend' | 'browser'; code?: string; message?: string; at?: string }[];
}

export interface ProxyCheck {
  ok: boolean;
  problems: string[];
  ignored: number;
  lines: string[];
}

// eslint-disable-next-line no-control-regex
const ANSI = /\u001b\[[0-9;]*m/g;
const PROXY_LINE = /proxy error|ws proxy/i;

/**
 * A `ws proxy error:` line is explained by one backend error, and a `ws proxy socket error:` line by
 * one browser error, of a record the recorder judged a teardown reset (vite-proxy-errors.ts). Every
 * other proxy line, and every record judged an error, is a problem.
 */
export function checkProxyLog(viteLog: string, records: ProxyRecord[]): ProxyCheck {
  const lines = viteLog
    .replace(ANSI, '')
    .split('\n')
    .filter((l) => PROXY_LINE.test(l));
  const problems: string[] = [];

  for (const r of records) {
    if (r.verdict !== 'error') continue;
    const codes = (r.errors ?? []).map((e) => `${e.leg}:${e.code ?? 'unknown'}`).join(', ');
    problems.push(`WebSocket ${r.url ?? '?'}: ${r.reason ?? 'error'} (${codes})`);
  }

  const budget = { backend: 0, browser: 0 };
  for (const r of records) {
    if (r.verdict !== 'teardown') continue;
    for (const e of r.errors ?? []) budget[e.leg] += 1;
  }

  let ignored = 0;
  for (const line of lines) {
    const text = line.replace(/^.*\[vite\]\s*/, '').trim();
    const leg = /^ws proxy error:?$/i.test(text)
      ? 'backend'
      : /^ws proxy socket error:?$/i.test(text)
        ? 'browser'
        : undefined;
    if (leg && budget[leg] > 0) {
      budget[leg] -= 1;
      ignored += 1;
    } else if (leg) {
      problems.push(`unexplained ${text} (no teardown record for it): ${line.trim()}`);
    } else {
      problems.push(`proxy line: ${line.trim()}`);
    }
  }
  return { ok: problems.length === 0, problems, ignored, lines };
}

export function readRecords(file: string): ProxyRecord[] {
  if (!existsSync(file)) return [];
  return readFileSync(file, 'utf8')
    .split('\n')
    .filter((l) => l.trim() !== '')
    .map((l) => JSON.parse(l) as ProxyRecord);
}

function main(argv: string[]): number {
  const [logFile, recordFile] = argv;
  if (!logFile) {
    console.error('usage: e2e-proxy-check.ts <vite.log> [records.jsonl]');
    return 2;
  }
  const result = checkProxyLog(
    readFileSync(logFile, 'utf8'),
    recordFile ? readRecords(recordFile) : [],
  );
  if (result.ok) {
    console.log(
      `ok: no proxy errors in the Vite log (${String(result.ignored)} WebSocket resets at teardown ignored)`,
    );
    return 0;
  }
  console.error('FAIL: the Vite log has proxy errors:');
  for (const p of result.problems) console.error(`  ${p}`);
  for (const l of result.lines.slice(0, 10)) console.error(l);
  return 1;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  process.exitCode = main(process.argv.slice(2));
}
