import { existsSync, readFileSync } from 'node:fs';
import { dirname, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import ts from 'typescript';
import { describe, expect, it } from 'vitest';

/**
 * The light entry (D1, D7): a consumer that imports `@wrapt/editor` must not pull TipTap, Yjs or
 * marked into its initial bundle. The static import graph of `src/index.ts` and `src/types.ts` is
 * read with the TypeScript compiler API; the bundle sizes per preset are checked by
 * `scripts/check-size.ts`.
 */
const read = (name: string): string => readFileSync(new URL(name, import.meta.url), 'utf8');

/**
 * The module specifiers a source evaluates when it loads: `import` and `export ... from` that are
 * not type-only. `import { type A } from` still evaluates the module, so it counts. Dynamic
 * `import()` is lazy and does not count.
 */
function valueSpecifiers(source: string, fileName = 'module.ts'): string[] {
  const file = ts.createSourceFile(fileName, source, ts.ScriptTarget.Latest, true);
  const out: string[] = [];
  for (const statement of file.statements) {
    if (ts.isImportDeclaration(statement)) {
      const clause = statement.importClause;
      if (clause?.phaseModifier === ts.SyntaxKind.TypeKeyword) continue;
      if (ts.isStringLiteral(statement.moduleSpecifier)) out.push(statement.moduleSpecifier.text);
    } else if (ts.isExportDeclaration(statement) && statement.moduleSpecifier !== undefined) {
      if (statement.isTypeOnly) continue;
      if (ts.isStringLiteral(statement.moduleSpecifier)) out.push(statement.moduleSpecifier.text);
    }
  }
  return out;
}

/** Everything the entry files load statically: bare specifiers, following relative imports. */
function staticGraph(entries: string[]): { bare: Set<string>; files: Set<string> } {
  const here = dirname(fileURLToPath(import.meta.url));
  const files = new Set<string>();
  const bare = new Set<string>();
  const stack = entries.map((entry) => resolve(here, entry));
  while (stack.length > 0) {
    const file = stack.pop() as string;
    if (files.has(file)) continue;
    files.add(file);
    for (const specifier of valueSpecifiers(readFileSync(file, 'utf8'), file)) {
      if (specifier.startsWith('.')) {
        const target = resolve(dirname(file), specifier);
        if (!existsSync(target))
          throw new Error(`${file} imports ${specifier}, which does not exist`);
        stack.push(target);
      } else {
        bare.add(specifier);
      }
    }
  }
  return { bare, files };
}

const HEAVY =
  /^(@tiptap\/|yjs$|yjs\/|y-protocols|marked$|prosemirror-|lib0|lucide-react|@wrapt\/ui)/;

describe('valueSpecifiers', () => {
  it('counts value imports and re-exports, not type-only ones or dynamic imports', () => {
    const source = [
      "import { a } from 'one';",
      "import type { B } from 'two';",
      "import { type C } from 'three';",
      "import 'four';",
      "export { d } from 'five';",
      "export type { E } from 'six';",
      "export * from 'seven';",
      "const lazy = () => import('eight');",
    ].join('\n');
    expect(valueSpecifiers(source)).toEqual(['one', 'three', 'four', 'five', 'seven']);
  });
});

describe('light entry', () => {
  it('src/index.ts statically imports only react and the surface helper, and loads the implementation lazily', () => {
    const source = read('./index.ts');
    expect(valueSpecifiers(source)).toEqual(['react', './surface.ts']);
    expect(source).toMatch(/lazy\(\(\) => import\('\.\/react\/RichTextEditorImpl\.tsx'\)\)/);
  });

  it('src/types.ts has type-only imports', () => {
    expect(valueSpecifiers(read('./types.ts'))).toEqual([]);
  });

  it('no value import of index.ts or types.ts reaches TipTap, ProseMirror, Yjs or marked', () => {
    const { bare, files } = staticGraph(['./index.ts', './types.ts']);
    expect([...bare].filter((specifier) => HEAVY.test(specifier))).toEqual([]);
    // the whole static graph is the entry files, the dependency-free surface helper and React
    expect([...files].map((file) => file.split('/').at(-1)).sort()).toEqual([
      'index.ts',
      'surface.ts',
      'types.ts',
    ]);
    expect([...bare]).toEqual(['react']);
  });

  it('exports every public type of the interface', () => {
    const source = read('./index.ts');
    for (const name of [
      'RichTextEditorProps',
      'EditorPreset',
      'EditorHostServices',
      'RefSuggestion',
      'PersonSuggestion',
      'CollabConnector',
      'CollabConnection',
      'CollabStatus',
      'CollabUser',
    ]) {
      expect(source).toContain(name);
    }
  });
});
