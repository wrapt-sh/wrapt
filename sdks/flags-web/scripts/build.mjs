// Builds the browser flags module: IIFE bundles for /_hx/x.js (module only) and /_hx/sx.js (tracker
// plus module in one file) and an ESM bundle for npm consumers.
//   node scripts/build.mjs [--out <dir>]      (default: dist)
import { rm } from 'node:fs/promises';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';
import { BANNER } from './banner.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const argv = process.argv.slice(2);
const outFlag = argv.indexOf('--out');
const out = outFlag >= 0 && argv[outFlag + 1] ? resolve(argv[outFlag + 1]) : join(root, 'dist');

const common = {
  bundle: true,
  minify: true,
  target: 'es2019',
  legalComments: 'none',
  // legalComments 'none' drops licence comments, so the notice is added back (banner.mjs).
  banner: { js: BANNER },
  logLevel: 'warning',
  absWorkingDir: root,
  // The vendored GrowthBook core reads process.env.NODE_ENV for its debug logging.
  define: { 'process.env.NODE_ENV': '"production"' },
};

await rm(out, { recursive: true, force: true });

for (const [name, entry] of Object.entries({ x: 'src/x.entry.ts', sx: 'src/sx.entry.ts' })) {
  await build({
    ...common,
    entryPoints: [entry],
    format: 'iife',
    outfile: join(out, `${name}.js`),
  });
}

await build({
  ...common,
  entryPoints: { index: 'src/index.ts' },
  format: 'esm',
  outdir: join(out, 'esm'),
});

console.log(`built ${out}`);
