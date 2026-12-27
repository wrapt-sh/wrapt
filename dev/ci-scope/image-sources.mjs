// Prints the paths that a stage of a Dockerfile copies from the build context, one per line
//: node image-sources.mjs <Dockerfile> <stage>. Node built-ins only.
import { readFileSync } from 'node:fs';
import { pathToFileURL } from 'node:url';

export function sourcesOf(dockerfile, stage) {
  const lines = dockerfile.replace(/\\\n/g, ' ').split('\n');
  const start = lines.findIndex((l) => new RegExp(`^FROM .* AS ${stage}$`).test(l));
  if (start < 0) throw new Error(`no stage ${stage}`);
  const next = lines.findIndex((l, i) => i > start && l.startsWith('FROM '));
  const copies = lines.slice(start + 1, next < 0 ? undefined : next).filter((l) => l.startsWith('COPY ') && !l.includes('--from='));
  const paths = copies.flatMap((l) => l.split(/\s+/).slice(1, -1).filter((w) => !w.startsWith('--')));
  if (paths.length === 0) throw new Error(`stage ${stage} copies nothing`);
  return [...new Set(paths)].sort();
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? '').href) {
  const [file, stage] = process.argv.slice(2);
  console.log(sourcesOf(readFileSync(file, 'utf8'), stage).join('\n'));
}
