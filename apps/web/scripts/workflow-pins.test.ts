import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { request, type IncomingHttpHeaders } from 'node:http';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { parse } from 'yaml';
import { createVisualServer } from '../visual/serve.ts';
import visualConfig from '../playwright.visual.config.ts';

// web.yml holds the frontend's heavy jobs and ci.yml, which calls it, the two cheap ones.
// `.github/tests/ci-tiers.test.mjs` checks how they are started.
const workflows = resolve(import.meta.dirname, '../../../.github/workflows');
const raw = readFileSync(resolve(workflows, 'web.yml'), 'utf8');
const ciRaw = readFileSync(resolve(workflows, 'ci.yml'), 'utf8');

interface Step {
  id?: string;
  name?: string;
  if?: string;
  run?: string;
  uses?: string;
  env?: Record<string, string>;
  with?: Record<string, unknown>;
}
interface Job {
  name?: string;
  needs?: string[];
  if?: string;
  'timeout-minutes'?: number;
  strategy?: {
    'fail-fast'?: boolean;
    matrix?: {
      include?: { name: string; filter: string; shard?: string }[];
      shard?: (string | number)[];
    };
  };
  steps: Step[];
}
interface Workflow {
  on: Record<string, unknown>;
  permissions: unknown;
  jobs: Record<string, Job>;
}
const workflow = parse(raw) as Workflow;
const ci = parse(ciRaw) as Workflow;

const CHEAP = ['web-checks', 'web-build'];
const jobs: Record<string, Job> = {
  ...workflow.jobs,
  ...Object.fromEntries(Object.entries(ci.jobs).filter(([name]) => CHEAP.includes(name))),
};
const job = (name: string): Job => {
  const j = jobs[name];
  if (!j) throw new Error(`no job ${name}`);
  return j;
};
const allSteps = Object.values(jobs).flatMap((j) => j.steps);

/** Index of the step whose script is exactly `cmd`; fails the test when there is none. */
// The web shards append `--shard=N/3`, so this step is matched by its prefix.
function testStep(steps: Step[]): Step {
  const step = steps.find((s) =>
    s.run?.trim().startsWith('pnpm --filter ${{ matrix.filter }} test:browser'),
  );
  expect(step, 'a step that runs test:browser').toBeDefined();
  return step as Step;
}
function at(steps: Step[], cmd: string): number {
  const i = steps.findIndex((s) => s.run?.trim() === cmd);
  expect(i, `a step that runs "${cmd}"`).toBeGreaterThanOrEqual(0);
  return i;
}
const treeCheck = (steps: Step[]) =>
  steps.findIndex(
    (s) => s.name === 'Build left the tree unchanged' || s.name === 'Tests left the tree unchanged',
  );
const uploadIndex = (steps: Step[]) =>
  steps.findIndex((s) => s.uses?.startsWith('actions/upload-artifact@'));

/** The static checks of the `web-checks` job, in order. Adding one (for example openapi:check) is one line here. */
const STATIC_CHECKS = [
  'pnpm format:check',
  'pnpm lint',
  'pnpm --filter web depcruise',
  'pnpm --filter @wrapt/ui theme:check',
  'pnpm --filter @wrapt/ui colors:check',
  'pnpm --filter web routes:check',
  'pnpm --filter @wrapt/api-client openapi:check',
  'pnpm typecheck',
  'pnpm --filter web typecheck:core',
];

describe('.github/workflows/web.yml and the web jobs of ci.yml', () => {
  it('pins every action to a 40-hex SHA with a version comment (ADR-0018 section 5)', () => {
    // A call of another workflow of this repository has no version.
    const usesLines = `${raw}\n${ciRaw}`
      .split('\n')
      .filter((line) => /^\s*(-\s+)?uses:/.test(line) && !line.includes('uses: ./'));
    expect(usesLines.length).toBeGreaterThan(0);
    for (const line of usesLines) {
      expect(line).toMatch(/uses:\s+[\w.-]+\/[\w.-]+@[0-9a-f]{40}\s+# v\d+\.\d+\.\d+\s*$/);
    }
    const uses = allSteps.flatMap((s) => (s.uses ? [s.uses] : []));
    expect(uses.length).toBeGreaterThan(0);
    for (const u of uses) expect(u).toMatch(/^[\w.-]+\/[\w.-]+@[0-9a-f]{40}$/);
  });

  it('does not persist checkout credentials', () => {
    const checkouts = allSteps.filter((s) => s.uses?.startsWith('actions/checkout@'));
    expect(checkouts).toHaveLength(5);
    for (const c of checkouts) expect(c.with?.['persist-credentials']).toBe(false);
  });

  it('grants only contents: read', () => {
    expect(workflow.permissions).toEqual({ contents: 'read' });
    expect(ci.permissions).toEqual({ contents: 'read' });
  });

  it('never uses pull_request_target', () => {
    for (const w of [workflow, ci]) expect(Object.keys(w.on)).not.toContain('pull_request_target');
    expect(raw + ciRaw).not.toContain('pull_request_target');
  });

  it('is only called by ci.yml, which runs on pull requests, the merge queue and main', () => {
    expect(Object.keys(workflow.on)).toEqual(['workflow_call']);
    expect(Object.keys(ci.on)).toEqual(
      expect.arrayContaining(['pull_request', 'merge_group', 'push']),
    );
    expect(ci.on.merge_group).toEqual({ types: ['checks_requested'] });
    expect(ci.on.push).toEqual({ branches: ['main'] });
  });

  it('has the unit, browser and visual jobs, and ci.yml the checks and the build', () => {
    expect(Object.keys(workflow.jobs)).toEqual(['unit', 'browser', 'visual']);
    expect(Object.keys(ci.jobs)).toEqual(expect.arrayContaining(CHEAP));
  });

  // Every job has a bounded timeout. The ceiling was 15 minutes until 2026-10-25, when the unit
  // tests alone reached 12 minutes and the checks job got 30; on 2026-10-27 passing checks runs
  // took 20-29 minutes and the checks job got 45, like the Rust test shards (see web.yml).
  it('gives every job a timeout of 45 minutes or less', () => {
    for (const [name, j] of Object.entries(jobs)) {
      const t = j['timeout-minutes'];
      expect(t, `${name} timeout`).toBeGreaterThan(0);
      expect(t, `${name} timeout`).toBeLessThanOrEqual(45);
    }
  });

  it('uploads one reports artifact per job with distinct names, after the tree check', () => {
    const names: string[] = [];
    for (const name of ['web-checks', 'unit', 'browser', 'web-build']) {
      const steps = job(name).steps;
      const up = uploadIndex(steps);
      expect(up, `${name} upload`).toBeGreaterThanOrEqual(0);
      expect(steps[up]?.if).toBe('always()');
      expect(steps[up]?.with?.['if-no-files-found']).toBe('ignore');
      const artifact = String(steps[up]?.with?.name);
      names.push(artifact);
      expect(artifact).toMatch(new RegExp(`^web-reports-${name.replace('web-', '')}`));
      // The tree check comes before the upload; build still runs read-only checks after it.
      expect(treeCheck(steps), `${name} tree check`).toBeGreaterThanOrEqual(0);
      expect(treeCheck(steps), `${name} tree check`).toBeLessThan(up);
      if (name !== 'web-build') expect(treeCheck(steps), `${name} tree check`).toBe(up - 1);
      const path = String(steps[up]?.with?.path);
      expect(path).toContain('apps/web/reports/');
      expect(path).toContain('packages/ui/reports/');
    }
    expect(new Set(names).size).toBe(names.length);
    expect(job('browser').steps[uploadIndex(job('browser').steps)]?.with?.name).toBe(
      'web-reports-browser-${{ matrix.name }}',
    );
  });

  describe('web-checks', () => {
    const steps = job('web-checks').steps;

    it('runs each static check in order, then the tree check', () => {
      let last = -1;
      for (const cmd of STATIC_CHECKS) {
        const i = at(steps, cmd);
        expect(i, cmd).toBeGreaterThan(last);
        last = i;
      }
      expect(treeCheck(steps)).toBeGreaterThan(last);
    });

    it('leaves the unit tests to the unit shards', () => {
      expect(steps.some((s) => s.run?.includes('test:unit'))).toBe(false);
    });

    it('installs with a frozen lockfile and needs no browser', () => {
      expect(at(steps, 'pnpm install --frozen-lockfile')).toBeLessThan(
        at(steps, STATIC_CHECKS[0] ?? ''),
      );
      expect(JSON.stringify(steps)).not.toContain('playwright');
    });
  });

  // The unit tests run in shards so that no job carries all of them (2026-10-30: 27 minutes in one
  // job). Every shard must run, and the shards must cover vitest's whole `--shard` range.
  describe('unit', () => {
    const j = job('unit');
    const steps = j.steps;

    it('runs the unit tests of every package in two shards, then the tree check', () => {
      expect(j.strategy?.matrix).toEqual({ shard: ['1/2', '2/2'] });
      expect(j.strategy?.['fail-fast']).toBe(false);
      const run = steps.findIndex((s) => s.name === 'Unit tests');
      expect(steps[run]?.run?.trim()).toBe(
        'pnpm -r --if-present run test:unit --shard=${{ matrix.shard }} --passWithNoTests',
      );
      // Without it Vitest leaves one of the runner's two cores idle.
      expect(steps[run]?.env).toEqual({ VITEST_MAX_WORKERS: '2' });
      expect(at(steps, 'pnpm install --frozen-lockfile')).toBeLessThan(run);
      expect(treeCheck(steps)).toBeGreaterThan(run);
    });
  });

  describe('browser', () => {
    const j = job('browser');
    const steps = j.steps;

    it('is a fail-fast-off matrix over ui, editor, charts, media and web', () => {
      expect(j.name).toBe('browser (${{ matrix.name }})');
      expect(j.strategy?.['fail-fast']).toBe(false);
      expect(j.strategy?.matrix?.include).toEqual([
        { name: 'ui', filter: '@wrapt/ui' },
        { name: 'editor', filter: '@wrapt/editor' },
        { name: 'charts', filter: '@wrapt/charts' },
        { name: 'media', filter: '@wrapt/media' },
        { name: 'web-1', filter: 'web', shard: '1/3' },
        { name: 'web-2', filter: 'web', shard: '2/3' },
        { name: 'web-3', filter: 'web', shard: '3/3' },
      ]);
    });

    it('shards web three ways, so every file runs in exactly one shard', () => {
      const shards = j.strategy?.matrix?.include?.filter((e) => e.filter === 'web') ?? [];
      expect(shards.map((e) => e.shard)).toEqual(['1/3', '2/3', '3/3']);
      expect(testStep(steps).run).toContain("format('--shard={0}', matrix.shard)");
    });

    it('caches ~/.cache/ms-playwright under a version key, installing only on a miss', () => {
      const version = steps.findIndex((s) => s.run?.includes('playwright --version'));
      expect(version).toBeGreaterThanOrEqual(0);
      const versionStep = steps[version];
      expect(versionStep?.id).toBeDefined();
      expect(versionStep?.run).toContain(
        'pnpm --filter ${{ matrix.filter }} exec playwright --version',
      );
      const cache = steps.findIndex((s) => s.uses?.startsWith('actions/cache@'));
      expect(cache).toBeGreaterThan(version);
      const c = steps[cache];
      expect(c?.id).toBeDefined();
      expect(c?.with?.path).toBe('~/.cache/ms-playwright');
      expect(c?.with?.key).toBe(
        `playwright-\${{ runner.os }}-\${{ runner.arch }}-\${{ steps.${versionStep?.id ?? ''}.outputs.version }}`,
      );
      const install = steps.findIndex((s) => s.run?.includes('playwright install'));
      expect(install).toBeGreaterThan(cache);
      const i = steps[install];
      expect(i?.run?.trim()).toBe(
        'pnpm --filter ${{ matrix.filter }} exec playwright install --only-shell chromium',
      );
      expect(i?.run).not.toContain('--with-deps');
      expect(i?.if).toBe(`steps.${c?.id ?? ''}.outputs.cache-hit != 'true'`);
      expect(raw).not.toMatch(/--with-deps\s+chromium|apt(-get)?\s+install/);
    });

    it('then runs test:browser and the Storybook build, then the tree check', () => {
      const install = steps.findIndex((s) => s.run?.includes('playwright install'));
      const test = steps.indexOf(testStep(steps));
      const storybook = at(steps, 'pnpm --filter ${{ matrix.filter }} storybook:build');
      expect(test).toBeGreaterThan(install);
      expect(storybook).toBeGreaterThan(test);
      expect(treeCheck(steps)).toBeGreaterThan(storybook);
    });
  });

  describe('web-build', () => {
    const steps = job('web-build').steps;

    it('builds, then checks the tree, then CSP, then budgets', () => {
      const build = at(steps, 'pnpm build');
      expect(steps[build]?.env?.HARNESS_RELEASE).toBe('${{ github.sha }}');
      const core = at(steps, 'pnpm --filter web build:core');
      const tree = treeCheck(steps);
      // Both web apps: the one with our plugins and the one of a release.
      const csp = at(
        steps,
        'pnpm --filter web csp:check --dist\npnpm --filter web csp:check --dist dist-core',
      );
      const budgets = at(steps, 'pnpm --filter web budgets\npnpm --filter web budgets --core');
      expect(build).toBeLessThan(core);
      expect(core).toBeLessThan(tree);
      expect(tree).toBeLessThan(csp);
      expect(csp).toBeLessThan(budgets);
      expect(uploadIndex(steps)).toBeGreaterThan(budgets);
    });
  });

  describe('visual', () => {
    it('splits the shards by test, not by file, and still runs one test at a time', () => {
      // By file, the four shards took 7-17 minutes: spec files differ a lot in size.
      // fullyParallel lets --shard deal single tests; workers: 1 keeps one browser at a time.
      expect(visualConfig.fullyParallel).toBe(true);
      expect(visualConfig.workers).toBe(1);
    });

    it('installs on the runner and builds the mock app before the pinned container comparison', () => {
      const visual = job('visual');
      expect(visual['timeout-minutes']).toBe(25);
      // Four shards (three were cancelled at 25 minutes on busy runners on 2026-12-14; two ran
      // 17-22 minutes each on 2026-12-07); workers stay 1 in the config.
      expect(visual.name).toBe('visual (${{ matrix.shard }}/4)');
      expect(visual.strategy?.['fail-fast']).toBe(false);
      expect(visual.strategy?.matrix).toEqual({ shard: [1, 2, 3, 4] });
      const steps = visual.steps;
      for (const action of ['actions/checkout@', 'pnpm/action-setup@', 'actions/setup-node@']) {
        expect(steps.some((step) => step.uses?.startsWith(action))).toBe(true);
      }
      const node = steps.find((step) => step.uses?.startsWith('actions/setup-node@'));
      expect(node?.with).toMatchObject({ 'node-version-file': '.node-version', cache: 'pnpm' });
      const install = at(steps, 'pnpm install --frozen-lockfile');
      const build = at(steps, 'pnpm --filter web visual:build');
      const comparison = steps.findIndex((step) => step.run?.includes('docker run'));
      expect(build).toBeGreaterThan(install);
      expect(comparison).toBeGreaterThan(build);
      const script = steps[comparison]?.run ?? '';
      expect(script).toContain('mcr.microsoft.com/playwright:v1.64.1-noble');
      expect(script).toContain('--ipc=host');
      expect(script).toContain('--user "$(id -u):$(id -g)"');
      expect(script).toContain('-e HOME=/tmp');
      expect(script).toContain('-e CI');
      expect(script).toContain('--volume "$PWD:/workspace"');
      expect(script).toContain('--workdir /workspace/apps/web');
      expect(script).toContain(
        'npx playwright test -c /workspace/apps/web/playwright.visual.config.ts',
      );
      expect(script).toContain('--shard=${{ matrix.shard }}/4');
      expect(script).not.toMatch(/--update-snapshots|pnpm install|vite build|playwright install/);
    });

    it('compares the plugins that a page loads in one shard, with the same browser', () => {
      const steps = job('visual').steps.filter((step) => step.if === 'matrix.shard == 1');
      expect(steps.map((step) => step.run?.split('\n')[0])).toEqual([
        'pnpm --filter web visual:build:plugins',
        'pnpm --filter @wrapt/plugin-web-sdk pack:try',
        'docker run --rm --platform linux/amd64 --ipc=host \\',
      ]);
      expect(steps[2]?.run).toContain('mcr.microsoft.com/playwright:v1.64.1-noble');
      expect(steps[2]?.run).toContain(
        'npx playwright test -c /workspace/apps/web/playwright.plugins.config.ts',
      );
    });

    it('uploads the HTML report and screenshot diffs after a failed comparison', () => {
      const steps = job('visual').steps;
      const comparison = steps.findIndex((step) => step.run?.includes('docker run'));
      const upload = uploadIndex(steps);
      expect(upload).toBeGreaterThan(comparison);
      expect(steps[upload]?.if).toBe('failure()');
      expect(steps[upload]?.with).toMatchObject({
        name: 'web-reports-visual-${{ matrix.shard }}',
        'if-no-files-found': 'ignore',
      });
      expect(String(steps[upload]?.with?.path)).toContain('apps/web/playwright-report/');
      expect(String(steps[upload]?.with?.path)).toContain('apps/web/test-results/');
    });
  });
});

// Keep server coverage in the existing node-project entry point; visual/*.visual.ts belongs to Playwright.
describe('visual static server', () => {
  let directory: string;
  let server: ReturnType<typeof createVisualServer> | undefined;
  let port = 0;
  const index = '<!doctype html><title>Fictional Wrapt visual build</title>';
  const assets = [
    ['app.js', 'text/javascript; charset=utf-8'],
    ['app.css', 'text/css; charset=utf-8'],
    ['index.html', 'text/html; charset=utf-8'],
    ['font.woff2', 'font/woff2'],
    ['icon.svg', 'image/svg+xml; charset=utf-8'],
    ['data.json', 'application/json; charset=utf-8'],
    ['image.png', 'image/png'],
  ] as const;

  beforeAll(async () => {
    directory = mkdtempSync(join(tmpdir(), 'wrapt-visual-server-'));
    const root = join(directory, 'dist-visual');
    mkdirSync(root);
    for (const [name] of assets) writeFileSync(join(root, name), name);
    writeFileSync(join(root, 'index.html'), index);
    writeFileSync(join(root, 'mockServiceWorker.js'), '// fictional worker');
    writeFileSync(join(directory, 'outside.js'), '// must stay outside');
    symlinkSync(join(directory, 'outside.js'), join(root, 'escape.js'));
    const running = createVisualServer(root);
    server = running;
    await new Promise<void>((done) => running.listen(0, '127.0.0.1', done));
    const address = running.address();
    if (!address || typeof address === 'string') throw new Error('No visual server port');
    port = address.port;
  });

  afterAll(async () => {
    const running = server;
    if (running) {
      await new Promise<void>((done, reject) => {
        running.close((error) => {
          if (error) reject(error);
          else done();
        });
      });
    }
    rmSync(directory, { recursive: true, force: true });
  });

  function get(path: string, method = 'GET') {
    return new Promise<{ status: number | undefined; headers: IncomingHttpHeaders; body: string }>(
      (done, reject) => {
        // Use the raw HTTP path: fetch/URL normalize literal ../ before the server sees it.
        const req = request({ hostname: '127.0.0.1', port, path, method }, (response) => {
          const chunks: Buffer[] = [];
          response.on('data', (chunk: Buffer) => chunks.push(chunk));
          response.on('error', reject);
          response.on('end', () => {
            done({
              status: response.statusCode,
              headers: response.headers,
              body: Buffer.concat(chunks).toString('utf8'),
            });
          });
        });
        req.on('error', reject);
        req.end();
      },
    );
  }

  it.each(assets)('serves %s with its content type', async (name, contentType) => {
    const response = await get(`/${name}?cache=off`);
    expect(response.status).toBe(200);
    expect(response.body).toBe(name === 'index.html' ? index : name);
    expect(response.headers['content-type']).toBe(contentType);
  });

  it.each(['/', '/tasks', '/tasks/', '/tasks?peek=T-301', '/tasks/T-301', '/admin/threads.skills'])(
    'falls back to index.html for the SPA path %s',
    async (path) => {
      const response = await get(path);
      expect(response.status).toBe(200);
      expect(response.body).toBe(index);
      expect(response.headers['content-type']).toBe('text/html; charset=utf-8');
    },
  );

  it('does not return the SPA for a missing asset', async () => {
    expect((await get('/missing.js')).status).toBe(404);
  });

  it.each(['/../outside.js', '/%2e%2e/outside.js', '/..%2Foutside.js', '/escape.js'])(
    'refuses traversal outside the build root: %s',
    async (path) => {
      const response = await get(path);
      expect(response.status).toBe(403);
      expect(response.body).not.toContain('must stay outside');
    },
  );

  it('allows the mock service worker to control the whole app', async () => {
    const response = await get('/mockServiceWorker.js');
    expect(response.status).toBe(200);
    expect(response.headers['service-worker-allowed']).toBe('/');
    expect((await get('/app.js')).headers['service-worker-allowed']).toBeUndefined();
  });

  it('supports HEAD without sending the file body', async () => {
    const response = await get('/tasks', 'HEAD');
    expect(response.status).toBe(200);
    expect(response.body).toBe('');
    expect(response.headers['content-length']).toBe(String(Buffer.byteLength(index)));
  });

  it('rejects malformed URL encoding', async () => {
    expect((await get('/%ZZ')).status).toBe(400);
  });
});
