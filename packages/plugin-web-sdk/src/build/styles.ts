/** The sheet of a plugin: the utility classes that its files use, built with the theme of Wrapt. */
/* eslint-disable @typescript-eslint/no-restricted-imports -- the build of a plugin's sheet */
import { compile } from '@tailwindcss/node';
import { Scanner } from '@tailwindcss/oxide';
/* eslint-enable @typescript-eslint/no-restricted-imports */
import { existsSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { markUtilities } from './mark.ts';

const here = (path: string) => fileURLToPath(new URL(path, import.meta.url));

/** In the packed SDK the theme and the kit's classes are files; in the repository they are its sources. */
const packed = existsSync(here('../kit-classes.json'));
const THEME = packed ? here('../styles') : here('../../../ui/src');
const SHELL = '../../../../apps/web/src/shell';
const KIT_SOURCES = [
  here('../../../ui/src'),
  here('../../../editor/src'),
  // The parts of the SDK that take a `className`.
  ...['entity', 'parts', 'people', 'projects'].map((folder) => here(`${SHELL}/${folder}`)),
];

/** Files that never reach a page. */
const NOT_SHIPPED = [
  '**/*.{test,stories,visual,spec}.{ts,tsx}',
  '**/{test,tests,mocks,__fixtures__,fixtures}/**',
];

export function classesIn(folders: readonly string[]): string[] {
  const scanner = new Scanner({
    sources: folders.flatMap((base) => [
      { base, pattern: '**/*.{ts,tsx,js,jsx}', negated: false },
      ...NOT_SHIPPED.map((pattern) => ({ base, pattern, negated: true })),
    ]),
  });
  return scanner.scan();
}

/**
 * The classes of the UI kit. A plugin passes class names to the kit's components, so their elements
 * carry the mark as well, and then all of their classes have to be in the plugin's sheet: with only
 * some of them there, the order of the rules would change.
 */
let kit: string[] | undefined;
export const kitClasses = (): string[] =>
  (kit ??= packed
    ? (JSON.parse(readFileSync(here('../kit-classes.json'), 'utf8')) as string[])
    : classesIn(KIT_SOURCES));

/** Tailwind with the theme of Wrapt by reference: the values stay the variables of the page. */
const input = () => `
@layer theme, base, components, utilities;
@reference 'tailwindcss/theme.css';
@reference '${join(THEME, 'theme.gen.css')}';
@reference '${join(THEME, 'variants.css')}';
@import 'tailwindcss/utilities.css' layer(utilities) source(none);
`;

/** Which of `names` are utility classes of Wrapt's theme (`hidden`, `container`). */
export async function utilitiesAmong(names: readonly string[]): Promise<ReadonlySet<string>> {
  const compiler = await compile(input(), { base: here('.'), onDependency: () => undefined });
  // One after another: a build has the rules of all those before it.
  let before = compiler.build([]);
  return new Set(
    names.filter((name) => {
      const now = compiler.build([name]);
      const isNew = now !== before;
      before = now;
      return isNew;
    }),
  );
}

/** The marked utility rules for the classes in `folders`, not minified. */
export async function pluginSheet(folders: readonly string[], mark: string): Promise<string> {
  const compiler = await compile(input(), { base: here('.'), onDependency: () => undefined });
  return markUtilities(compiler.build([...kitClasses(), ...classesIn(folders)]), mark);
}
