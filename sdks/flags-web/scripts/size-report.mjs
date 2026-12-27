// Reports the gzip size of the flags bundles. A report, never a gate (owner rule 2026-10-25): the
// exit code is always 0, also when a file is over its design budget or missing.
//   node scripts/size-report.mjs [--dir <dir>]      (default: dist)
import { appendFileSync, existsSync, readFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { gzipSync } from 'node:zlib';

try {
  const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
  const argv = process.argv.slice(2);
  const dirFlag = argv.indexOf('--dir');
  const dir = dirFlag >= 0 && argv[dirFlag + 1] ? resolve(argv[dirFlag + 1]) : join(root, 'dist');

  // Design budgets (ADR-0071 section 9, ADR-0063), shown for information.
  const files = [
    { file: 'x.js', what: 'flags module', budgetKb: 12 },
    // The tracker's 6 KB (ADR-0063) and the module's 12 KB are separate budgets.
    { file: 'sx.js', what: 'tracker + flags', budgetKb: 18 },
  ];

  const rows = files.map((f) => {
    const path = join(dir, f.file);
    if (!existsSync(path)) return { ...f, gzip: undefined };
    return { ...f, gzip: gzipSync(readFileSync(path), { level: 9 }).length };
  });

  const status = (r) =>
    r.gzip === undefined ? 'missing' : r.gzip > r.budgetKb * 1024 ? 'over budget' : 'within budget';

  const lines = [
    'Flags bundle sizes (gzip; budgets are ADR-0071 design goals, not gates)',
    '',
    `${'file'.padEnd(8)}${'what'.padEnd(18)}${'gzip bytes'.padEnd(12)}${'budget'.padEnd(8)}status`,
    ...rows.map(
      (r) =>
        `${r.file.padEnd(8)}${r.what.padEnd(18)}${String(r.gzip ?? '-').padEnd(12)}${`${r.budgetKb} KB`.padEnd(8)}${status(r)}`,
    ),
  ];
  const missing = rows.filter((r) => r.gzip === undefined).map((r) => r.file);
  if (missing.length > 0) {
    lines.push('', `Note: missing ${missing.join(', ')} in ${dir}; run the build first.`);
  }
  console.log(lines.join('\n'));

  const summary = process.env.GITHUB_STEP_SUMMARY;
  if (summary) {
    const md = [
      '',
      '### Flags bundle sizes',
      '',
      '| File | gzip (bytes) | Design budget | Status |',
      '| --- | ---: | ---: | --- |',
      ...rows.map(
        (r) => `| ${r.file} (${r.what}) | ${r.gzip ?? '-'} | ${r.budgetKb} KB | ${status(r)} |`,
      ),
      '',
      'Report only: sizes are never a gate.',
      '',
    ];
    appendFileSync(summary, md.join('\n'));
  }
} catch (err) {
  // A report must never fail the job.
  console.log(`size report skipped: ${err instanceof Error ? err.message : String(err)}`);
}
process.exitCode = 0;
