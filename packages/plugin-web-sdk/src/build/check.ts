/** What a plugin may import, and whether the built files stay within it. */
import { SHARED_LIBRARIES } from '../shared.ts';

const SDK = '@wrapt/plugin-web-sdk';

export class PluginBuildError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'PluginBuildError';
  }
}

/** Why a file of a plugin may not import `specifier`; undefined when it may. */
export function refusal(specifier: string): string | undefined {
  if (specifier in SHARED_LIBRARIES) return undefined;
  if (specifier.startsWith('@wrapt/')) {
    const offered = Object.keys(SHARED_LIBRARIES).filter((name) => name.startsWith(SDK));
    return `"${specifier}" is a part of Wrapt that plugins cannot use. The SDK offers ${offered.join(', ')}.`;
  }
  // Another file of a library that Wrapt shares would be a second copy of it.
  const shared = Object.values(SHARED_LIBRARIES).find(
    ({ package: name }) =>
      name !== null && (specifier === name || specifier.startsWith(`${name}/`)),
  );
  return shared
    ? `"${specifier}": of ${shared.package ?? ''} Wrapt shares ${Object.keys(SHARED_LIBRARIES)
        .filter((name) => SHARED_LIBRARIES[name]?.package === shared.package)
        .join(', ')}.`
    : undefined;
}

interface Node {
  type: string;
  source?: { value?: unknown } | null;
  specifiers?: { type: string; imported?: { name?: string; value?: string } }[];
}

/** The names that a built file takes from the shared libraries and that they do not have. */
export function missingNames(program: { body: readonly unknown[] }): string[] {
  return (program.body as Node[]).flatMap((node) => {
    const from = node.source?.value;
    if (node.type !== 'ImportDeclaration' || typeof from !== 'string') return [];
    const library = SHARED_LIBRARIES[from];
    if (!library) return [];
    return (node.specifiers ?? []).flatMap((specifier) => {
      if (specifier.type === 'ImportNamespaceSpecifier') return [];
      const name =
        specifier.type === 'ImportDefaultSpecifier'
          ? 'default'
          : (specifier.imported?.name ?? specifier.imported?.value ?? '');
      return library.names.includes(name) ? [] : [`${name} from "${from}"`];
    });
  });
}
