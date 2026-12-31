/**
 * The libraries that Wrapt and its plugins share, from `shared.json`: the specifier a plugin
 * imports, the version it must be built against and the names it may use. Node code.
 */
import list from '../shared.json' with { type: 'json' };
import { SHARED_KEY } from './host.ts';

export interface SharedLibrary {
  /** The npm package and its exact version; `null` for the SDK itself and its parts. */
  package: string | null;
  version: string | null;
  names: readonly string[];
}

export const SHARED_LIBRARIES: Readonly<Record<string, SharedLibrary>> = list;

/** `@tanstack/react-query` as a part of a file name. */
export const fileName = (specifier: string): string =>
  specifier.replace(/^@/, '').replaceAll('/', '-');

/**
 * The file that the import map gives for a specifier: it hands out what the app registered under
 * `SHARED_KEY`, so it holds no code and there is one copy of every library.
 */
export function shimText(specifier: string): string {
  const library = SHARED_LIBRARIES[specifier];
  if (!library) throw new Error(`"${specifier}" is not a shared library`);
  const named = library.names.filter((name) => name !== 'default');
  return [
    `const m=globalThis[Symbol.for(${JSON.stringify(SHARED_KEY)})][${JSON.stringify(specifier)}];`,
    ...(library.names.includes('default') ? ['export default m.default;'] : []),
    `export const {${named.join(',')}}=m;`,
    '',
  ].join('\n');
}
