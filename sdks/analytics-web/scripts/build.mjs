// Builds the tracker: IIFE bundles for /_hx/s.js, /_hx/a.js, /_hx/f.js and ESM bundles for npm
// consumers (core bundled in, so the published tracker keeps zero runtime dependencies).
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
};

// Property names that are internal to the bundle: a `_` prefix plus a few core option names. Wire
// keys, the public `hx` API, module-host methods and DOM names are never listed here.
const INTERNAL_PROPS =
  /^(_[a-z]|baseMs$|capMs$|maxBytes$|maxCount$|envelopeBytes$|allowAnonymous$|requests$|dropped$|loadModules$)/;

await rm(out, { recursive: true, force: true });

const iife = {
  s: 'src/global.ts',
  a: 'src/modules/autocapture.entry.ts',
  f: 'src/modules/forms.entry.ts',
};
for (const [name, entry] of Object.entries(iife)) {
  await build({
    ...common,
    entryPoints: [entry],
    format: 'iife',
    ...(name === 's' ? { mangleProps: INTERNAL_PROPS } : {}),
    outfile: join(out, `${name}.js`),
  });
}

await build({
  ...common,
  entryPoints: {
    index: 'src/index.ts',
    autocapture: 'src/modules/autocapture.ts',
    forms: 'src/modules/forms.ts',
  },
  format: 'esm',
  outdir: join(out, 'esm'),
});

console.log(`built ${out}`);
