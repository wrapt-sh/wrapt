import { describe, expect, it } from 'vitest';
import { edgesOf, fromSrc, sourceFiles, srcRoot, staticClosure } from './import-graph.ts';
import { join } from 'node:path';

// PF-19: what a screen loads is decided by its static imports. `mustBeLazy` in budgets.json reads
// the build, matches exact files and checks only the entry closure, so these rules live here.
describe('source import graph', () => {
  it('the Boards list route loads no canvas file, no board engine root and no Yjs', () => {
    const { files, packages } = staticClosure(join(srcRoot, 'modules/boards/routes/index.tsx'));
    const names = [...files].map(fromSrc);
    expect(names.filter((name) => name.startsWith('modules/boards/canvas/'))).toEqual([]);
    expect(names.filter((name) => name.startsWith('modules/boards/collab'))).toEqual([]);
    // `@wrapt/board-engine/palette` (the sticky colours) is the one allowed subpath.
    expect(
      [...packages].filter(
        (pkg) =>
          (pkg === '@wrapt/board-engine' || pkg.startsWith('@wrapt/board-engine/')) &&
          pkg !== '@wrapt/board-engine/palette',
      ),
    ).toEqual([]);
    expect([...packages].filter((pkg) => pkg === 'yjs' || pkg.startsWith('yjs/'))).toEqual([]);
  });

  it('the shell never imports a module api file or search params', () => {
    const offenders = sourceFiles(join(srcRoot, 'shell')).flatMap((file) =>
      edgesOf(file)
        .filter((edge) => /(^|\/)modules\/[^/]+\/(api|search-params)(\.ts)?$/.test(edge.spec))
        .map((edge) => `${fromSrc(file)} -> ${edge.spec}`),
    );
    expect(offenders).toEqual([]);
  });

  it('the shell files that render Markdown are reached only through a dynamic import', () => {
    const files = sourceFiles();
    const renderers = files.filter((file) =>
      edgesOf(file).some((edge) => edge.spec === '@wrapt/ui' && edge.names.includes('Markdown')),
    );
    const shellRenderers = renderers.filter((file) => fromSrc(file).startsWith('shell/'));
    expect(shellRenderers.map(fromSrc).sort()).toEqual([
      'shell/comments/MarkdownView.tsx',
      // The kit's Markdown for plugins (`ui.tsx`).
      'shell/plugin-host/Markdown.tsx',
    ]);
    for (const renderer of shellRenderers) {
      const importers = files.flatMap((file) =>
        edgesOf(file)
          .filter((edge) => edge.target === renderer)
          .map((edge) => ({ file: fromSrc(file), dynamic: edge.dynamic })),
      );
      expect(importers.filter((importer) => !importer.dynamic)).toEqual([]);
      expect(importers.filter((importer) => importer.dynamic)).not.toEqual([]);
    }
  });

  it('the Markdown components in the shell use the lazy MarkdownText', () => {
    const lazyEntry = join(srcRoot, 'shell/comments/MarkdownText.tsx');
    const { files } = staticClosure(lazyEntry);
    expect([...files].map(fromSrc)).not.toContain('shell/comments/MarkdownView.tsx');
  });
});
