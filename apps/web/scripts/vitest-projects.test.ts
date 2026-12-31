import { globSync } from 'node:fs';
import { matchesGlob } from 'node:path';
import { describe, expect, it } from 'vitest';
import config from '../vitest.config.ts';

interface ProjectLike {
  test?: {
    name?: string;
    include?: string[];
    exclude?: string[];
    browser?: { enabled?: boolean; screenshotFailures?: boolean };
  };
}

const root = new URL('..', import.meta.url).pathname;
const allProjects = (config as { test?: { projects?: ProjectLike[] } }).test?.projects ?? [];
const projects = allProjects.filter((p) => p.test?.include !== undefined);

function project(name: string) {
  const found = projects.find((p) => p.test?.name === name);
  if (!found?.test?.include) throw new Error(`no project ${name} with an include list`);
  const { include, exclude = [] } = found.test;
  return {
    matches: (file: string) =>
      include.some((g) => matchesGlob(file, g)) && !exclude.some((g) => matchesGlob(file, g)),
    collected: () =>
      globSync(include, { cwd: root })
        .map((f) => f.split('\\').join('/'))
        .filter((f) => !exclude.some((g) => matchesGlob(f, g)))
        .sort(),
  };
}

const JOURNEY = 'src/test/journeys/peek-history.browser.test.tsx';

describe('Vitest projects collect the right files', () => {
  it('declares node, dom, core and browser projects with include lists', () => {
    expect(projects.map((p) => p.test?.name)).toEqual(['node', 'dom', 'core', 'browser']);
  });

  it('keeps journey files out of the dom project and unit tests out of the browser project', () => {
    expect(project('dom').matches(JOURNEY)).toBe(false);
    expect(project('browser').matches(JOURNEY)).toBe(true);
    expect(project('dom').matches('src/shell/registry.test.ts')).toBe(true);
    expect(project('dom').matches('src/shell/frame/focus.test.tsx')).toBe(true);
    expect(project('browser').matches('src/shell/registry.test.ts')).toBe(false);
    expect(project('browser').matches('src/shell/frame/focus.test.tsx')).toBe(false);
  });

  it('runs the tests of the core only against the core', () => {
    const test = 'src/shell/home/Home.core.test.tsx';
    expect(project('core').matches(test)).toBe(true);
    expect(project('dom').matches(test)).toBe(false);
    expect(project('core').matches('src/shell/frame/focus.test.tsx')).toBe(false);
  });

  it('collects no *.browser.test.tsx file in dom and only those in browser (real files)', () => {
    expect(
      project('dom')
        .collected()
        .filter((f) => f.endsWith('.browser.test.tsx')),
    ).toEqual([]);
    for (const f of project('browser').collected()) expect(f).toMatch(/\.browser\.test\.tsx$/);
  });

  it('collects the script tests in node and nothing from src', () => {
    const files = project('node').collected();
    expect(files).toContain('scripts/vitest-projects.test.ts');
    expect(files.filter((f) => f.startsWith('src/'))).toEqual([]);
    expect(files.some((f) => f.includes('fixtures'))).toBe(false);
  });
});

describe('browser projects leave no failure screenshots behind', () => {
  it('turns screenshotFailures off in browser, stories-light and stories-dark', () => {
    const browserProjects = allProjects.filter((p) => p.test?.browser?.enabled === true);
    expect(browserProjects.map((p) => p.test?.name)).toEqual([
      'browser',
      'stories-light',
      'stories-dark',
    ]);
    for (const p of browserProjects) expect(p.test?.browser?.screenshotFailures).toBe(false);
  });
});
