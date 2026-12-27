import { globSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { afterAll, describe, expect, it } from 'vitest';
import { parse } from 'yaml';

/**
 * CI runs every Vitest project (plan D10). Test-bearing packages are discovered from
 * pnpm-workspace.yaml, never from a fixed list. Each project must be in exactly one of
 * the package's `test:unit` and `test:browser` scripts, and the workflow must run both.
 */

interface Project {
  name: string;
  browser: boolean;
}
interface TestPackage {
  name: string;
  dir: string;
  scripts: Record<string, string>;
  projects: Project[];
}

const repoRoot = resolve(import.meta.dirname, '../../..');

function workspaceDirs(root: string): string[] {
  const { packages = [] } = parse(readFileSync(join(root, 'pnpm-workspace.yaml'), 'utf8')) as {
    packages?: string[];
  };
  const include = packages.filter((p) => !p.startsWith('!'));
  const exclude = packages.filter((p) => p.startsWith('!')).map((p) => p.slice(1));
  const found = globSync(include.map((p) => `${p}/package.json`).sort(), {
    cwd: root,
    exclude: (name) => exclude.length > 0 && exclude.includes(name),
  });
  return found.map((f) => dirname(f).split('\\').join('/')).sort();
}

async function loadProjects(dir: string, configFile: string): Promise<Project[]> {
  const mod = (await import(pathToFileURL(join(dir, configFile)).href)) as {
    default: {
      test?: {
        name?: string;
        browser?: { enabled?: boolean };
        projects?: { test?: { name?: string; browser?: { enabled?: boolean } } }[];
      };
    };
  };
  const test = mod.default.test;
  const entries = test?.projects ?? [{ test }];
  return entries.map((p, i) => ({
    name: p.test?.name ?? `#${String(i)}`,
    browser: p.test?.browser?.enabled === true,
  }));
}

async function discover(root: string): Promise<TestPackage[]> {
  const result: TestPackage[] = [];
  for (const rel of workspaceDirs(root)) {
    const dir = join(root, rel);
    const configs = globSync('vitest.config.*', { cwd: dir });
    const config = configs[0];
    if (config === undefined) continue;
    const pkg = JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8')) as {
      name: string;
      scripts?: Record<string, string>;
    };
    result.push({
      name: pkg.name,
      dir: rel,
      scripts: pkg.scripts ?? {},
      projects: await loadProjects(dir, config),
    });
  }
  return result;
}

/** The `--project` values of a script, or undefined when the script is missing or names none. */
function projectArgs(script: string | undefined): string[] {
  if (script === undefined) return [];
  const tokens = script.split(/\s+/);
  const names: string[] = [];
  tokens.forEach((t, i) => {
    if (t === '--project' && tokens[i + 1] !== undefined) names.push(tokens[i + 1] as string);
    else if (t.startsWith('--project=')) names.push(t.slice('--project='.length));
  });
  return names;
}

function checkScripts(packages: TestPackage[]): string[] {
  const errors: string[] = [];
  for (const pkg of packages) {
    const unit = projectArgs(pkg.scripts['test:unit']);
    const browser = projectArgs(pkg.scripts['test:browser']);
    const nonBrowser = pkg.projects.filter((p) => !p.browser);
    const browserProjects = pkg.projects.filter((p) => p.browser);
    if (nonBrowser.length > 0 && pkg.scripts['test:unit'] === undefined)
      errors.push(`${pkg.name}: has non-browser projects but no test:unit script`);
    if (browserProjects.length > 0 && pkg.scripts['test:browser'] === undefined)
      errors.push(`${pkg.name}: has browser projects but no test:browser script`);
    for (const p of pkg.projects) {
      const inUnit = unit.includes(p.name);
      const inBrowser = browser.includes(p.name);
      if (p.browser && inUnit)
        errors.push(`${pkg.name}: browser project ${p.name} is in test:unit`);
      if (!p.browser && inBrowser)
        errors.push(`${pkg.name}: non-browser project ${p.name} is in test:browser`);
      if (!inUnit && !inBrowser) errors.push(`${pkg.name}: project ${p.name} is in neither script`);
      if (inUnit && inBrowser) errors.push(`${pkg.name}: project ${p.name} is in both scripts`);
    }
    for (const n of [...unit, ...browser])
      if (!pkg.projects.some((p) => p.name === n))
        errors.push(`${pkg.name}: a script names the unknown project ${n}`);
  }
  return errors;
}

interface Workflow {
  jobs: Record<
    string,
    {
      strategy?: {
        matrix?: { include?: { name?: string; filter?: string }[]; shard?: string[] };
      };
      steps: { run?: string }[];
    }
  >;
}

function checkWorkflow(workflow: Workflow, packages: TestPackage[]): string[] {
  const errors: string[] = [];
  const runs = (job: string) => (workflow.jobs[job]?.steps ?? []).flatMap((s) => s.run ?? []);
  // The unit tests run in shards (2026-10-30): every package's test:unit, with vitest's --shard
  // taken from the matrix, and the matrix must be exactly 1/N .. N/N so every file runs once.
  if (
    !runs('unit').some((r) =>
      /^pnpm -r --if-present run test:unit --shard=\$\{\{ matrix\.shard \}\}( --passWithNoTests)?$/.test(
        r.trim(),
      ),
    )
  )
    errors.push('the unit job does not run `test:unit` of every package with its matrix shard');
  const shards = workflow.jobs.unit?.strategy?.matrix?.shard ?? [];
  const count = Number(shards[0]?.split('/')[1]);
  if (
    !(count >= 1) ||
    shards.join(',') !==
      Array.from({ length: count }, (_, i) => `${String(i + 1)}/${String(count)}`).join(',')
  )
    errors.push('the unit job matrix is not the shards 1/N to N/N');
  const matrix = workflow.jobs.browser?.strategy?.matrix?.include ?? [];
  const browserRuns = runs('browser');
  const needsBrowserJob = (p: TestPackage) =>
    p.projects.some((x) => x.browser) || p.scripts['test:browser'] !== undefined;
  for (const pkg of packages.filter(needsBrowserJob)) {
    const entry = matrix.find((m) => m.filter === pkg.name);
    if (entry === undefined) {
      errors.push(`${pkg.name}: no browser matrix entry has the filter ${pkg.name}`);
      continue;
    }
    const runsIt = browserRuns.some((r) => {
      const m = /^pnpm --filter (.+?) test:browser(?: .*)?$/.exec(r.trim());
      return m !== null && (m[1] === pkg.name || m[1] === '${{ matrix.filter }}');
    });
    if (!runsIt)
      errors.push(`${pkg.name}: the browser job does not run test:browser with its filter`);
  }
  return errors;
}

const web = parse(readFileSync(join(repoRoot, '.github/workflows/web.yml'), 'utf8')) as Workflow;

describe('every Vitest project runs in CI (plan D10)', () => {
  it('discovers the test-bearing packages from pnpm-workspace.yaml', async () => {
    const names = (await discover(repoRoot)).map((p) => p.name);
    expect(names).toEqual(expect.arrayContaining(['web', '@wrapt/ui', '@wrapt/api-client']));
  });

  it('puts each project of the real repo in exactly one script', async () => {
    expect(checkScripts(await discover(repoRoot))).toEqual([]);
  });

  it('has a root test:unit and test:browser that reach every package', () => {
    const root = JSON.parse(readFileSync(join(repoRoot, 'package.json'), 'utf8')) as {
      scripts: Record<string, string>;
    };
    expect(root.scripts['test:unit']).toBe('pnpm -r --if-present test:unit');
    expect(root.scripts['test:browser']).toBe('pnpm -r --if-present test:browser');
  });

  it('runs them in web.yml: root test:unit in checks, every browser package in the matrix', async () => {
    expect(checkWorkflow(web, await discover(repoRoot))).toEqual([]);
  });
});

describe('self-tests on a temporary workspace', () => {
  const tmp = mkdtempSync(join(tmpdir(), 'ci-test-split-'));
  afterAll(() => {
    rmSync(tmp, { recursive: true, force: true });
  });
  let n = 0;

  /** Writes a workspace with one package; the config is plain data, loaded like a real one. */
  async function fixture(
    scripts: Record<string, string>,
    projects: { name: string; browser?: boolean }[],
  ): Promise<TestPackage[]> {
    const root = join(tmp, `ws${String(n++)}`);
    mkdirSync(join(root, 'packages/pkg'), { recursive: true });
    writeFileSync(join(root, 'pnpm-workspace.yaml'), 'packages:\n  - packages/*\n');
    writeFileSync(
      join(root, 'packages/pkg/package.json'),
      JSON.stringify({ name: 'pkg', scripts }),
    );
    const entries = projects.map((p) => ({
      test: { name: p.name, ...(p.browser ? { browser: { enabled: true } } : {}) },
    }));
    writeFileSync(
      join(root, 'packages/pkg/vitest.config.mjs'),
      `export default ${JSON.stringify({ test: { projects: entries } })};\n`,
    );
    return discover(root);
  }

  const projects = [{ name: 'unit' }, { name: 'browser', browser: true }];

  it('accepts a correct split', async () => {
    const pkgs = await fixture(
      {
        'test:unit': 'vitest run --project unit',
        'test:browser': 'vitest run --project=browser',
      },
      projects,
    );
    expect(checkScripts(pkgs)).toEqual([]);
  });

  it('fails a package with a Vitest config and no test:unit', async () => {
    const pkgs = await fixture({ 'test:browser': 'vitest run --project browser' }, projects);
    expect(checkScripts(pkgs).join('\n')).toContain('no test:unit script');
  });

  it('fails a browser project listed in test:unit', async () => {
    const pkgs = await fixture(
      {
        'test:unit': 'vitest run --project unit --project browser',
        'test:browser': 'vitest run --project browser',
      },
      projects,
    );
    expect(checkScripts(pkgs).join('\n')).toContain('browser project browser is in test:unit');
  });

  it('fails a project that is in neither script', async () => {
    const pkgs = await fixture(
      { 'test:unit': 'vitest run --project unit', 'test:browser': 'vitest run --project browser' },
      [...projects, { name: 'dom' }],
    );
    expect(checkScripts(pkgs).join('\n')).toContain('project dom is in neither script');
  });

  it('fails a browser package without a test:browser script', async () => {
    const pkgs = await fixture({ 'test:unit': 'vitest run --project unit' }, projects);
    expect(checkScripts(pkgs).join('\n')).toContain('no test:browser script');
  });

  it('fails a non-browser project listed in test:browser', async () => {
    const pkgs = await fixture(
      {
        'test:unit': 'vitest run --project unit',
        'test:browser': 'vitest run --project browser --project dom',
      },
      [...projects, { name: 'dom' }],
    );
    expect(checkScripts(pkgs).join('\n')).toContain('non-browser project dom is in test:browser');
  });

  it('fails a package with a test:browser script and no browser matrix entry', async () => {
    const pkgs = await fixture(
      { 'test:unit': 'vitest run --project unit', 'test:browser': 'vitest run --project browser' },
      projects,
    );
    expect(checkWorkflow(web, pkgs).join('\n')).toContain('pkg: no browser matrix entry');
  });

  it('fails a package whose test:browser script exists but that has no browser project', async () => {
    const pkgs = await fixture(
      { 'test:unit': 'vitest run --project unit', 'test:browser': 'vitest run --project unit' },
      [{ name: 'unit' }],
    );
    expect(checkWorkflow(web, pkgs).join('\n')).toContain('pkg: no browser matrix entry');
  });

  it('fails a workflow copy whose browser matrix lacks ui', async () => {
    const packages = await discover(repoRoot);
    const copy = structuredClone(web);
    const matrix = copy.jobs.browser?.strategy?.matrix;
    if (matrix?.include) matrix.include = matrix.include.filter((m) => m.filter !== '@wrapt/ui');
    expect(checkWorkflow(copy, packages).join('\n')).toContain('@wrapt/ui: no browser matrix');
  });

  it('fails a workflow copy whose unit job does not run test:unit', async () => {
    const copy = structuredClone(web);
    const unit = copy.jobs.unit;
    if (unit) unit.steps = unit.steps.filter((s) => !s.run?.includes('test:unit'));
    expect(checkWorkflow(copy, await discover(repoRoot)).join('\n')).toContain('test:unit');
  });

  it('fails a workflow copy whose unit shards skip one', async () => {
    const copy = structuredClone(web);
    const matrix = copy.jobs.unit?.strategy?.matrix;
    if (matrix) matrix.shard = ['1/4', '2/4', '4/4'];
    expect(checkWorkflow(copy, await discover(repoRoot)).join('\n')).toContain('1/N to N/N');
  });
});
