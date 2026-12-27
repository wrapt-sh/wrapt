// Writes dist/THIRD_PARTY_NOTICES.txt for the web app: the generated apps/web/THIRD_PARTY_NOTICES.md
// (node dev/licences/notices.mjs generate) followed by the two font licence texts. Runs at the end
// of `build`, so the notices ship with the static files.
//   node scripts/emit-notices.mjs [--out <dir>]      (default: dist)
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const FONTS = [
  ['Inter', 'inter'],
  ['JetBrains Mono', 'jetbrains-mono'],
];

export function emitNotices({ notices, fontsDir, outDir }) {
  if (!existsSync(notices)) {
    throw new Error(
      `${notices} is missing. It is generated: run \`node dev/licences/notices.mjs generate\` ` +
        '(JS notices need pnpm install first; CI uploads the regenerated files as an artifact).',
    );
  }
  let text = readFileSync(notices, 'utf8').replace(/\s*$/, '\n');
  // The Docker build context of the images holds apps/, packages/ and sdks/ only, not third_party/.
  // The generated notices already embed each font's licence text, so the verbatim copies are an
  // addition that is skipped when the directory is absent (never a failed image build).
  for (const [name, dir] of existsSync(fontsDir) ? FONTS : []) {
    const file = join(fontsDir, dir, 'OFL.txt');
    if (!existsSync(file)) throw new Error(`${file} is missing (font licence of ${name}).`);
    text += `\n\n---\n\n${name}: SIL Open Font License 1.1\n\n${readFileSync(file, 'utf8')}`;
  }
  mkdirSync(outDir, { recursive: true });
  const out = join(outDir, 'THIRD_PARTY_NOTICES.txt');
  writeFileSync(out, text);
  return out;
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const argv = process.argv.slice(2);
  const i = argv.indexOf('--out');
  const outDir = i >= 0 && argv[i + 1] ? resolve(argv[i + 1]) : join(root, 'dist');
  const out = emitNotices({
    notices: join(root, 'THIRD_PARTY_NOTICES.md'),
    fontsDir: resolve(root, '../../third_party/fonts'),
    outDir,
  });
  console.log(`wrote ${out}`);
}
