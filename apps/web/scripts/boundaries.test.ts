import { execFileSync } from 'node:child_process';
import {
  cpSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  symlinkSync,
  writeFileSync,
} from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { cruise } from 'dependency-cruiser';
import extractDepcruiseConfig from 'dependency-cruiser/config-utl/extract-depcruise-config';
import extractTSConfig from 'dependency-cruiser/config-utl/extract-ts-config';
import { ESLint } from 'eslint';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

const webRoot = resolve(import.meta.dirname, '..');
const fixtureRoot = join(import.meta.dirname, 'fixtures', 'boundaries');
const SRC = 'apps/web/src';

describe('ESLint boundary rules', () => {
  let results: Map<string, ESLint.LintResult>;

  beforeAll(async () => {
    const eslint = new ESLint({ cwd: fixtureRoot });
    const all = await eslint.lintFiles(['apps', 'packages', 'plugins']);
    const ui = new ESLint({
      cwd: fixtureRoot,
      overrideConfigFile: join(fixtureRoot, 'eslint.ui.config.js'),
    });
    const uiResults = await ui.lintFiles(['packages/ui']);
    results = new Map(
      [...all, ...uiResults].map((r) => [r.filePath.slice(fixtureRoot.length + 1), r]),
    );
  }, 120_000);

  const errorsOf = (file: string) => {
    const result = results.get(file);
    if (!result) throw new Error(`Not linted: ${file}`);
    return result.messages.filter((m) => m.severity === 2);
  };
  const ruleIds = (file: string) => errorsOf(file).map((m) => m.ruleId);

  it('rejects a module importing shell internals', () => {
    expect(ruleIds(`${SRC}/modules/lint-shell/page.ts`)).toEqual(['no-restricted-imports']);
  });

  it('rejects a module importing the router', () => {
    expect(ruleIds(`${SRC}/modules/lint-shell/router.ts`)).toEqual(['no-restricted-imports']);
  });

  it('rejects a module importing the routes', () => {
    expect(ruleIds(`${SRC}/modules/lint-shell/routes.ts`)).toEqual(['no-restricted-imports']);
  });

  it('allows a module importing @/shell/sdk', () => {
    expect(errorsOf(`${SRC}/modules/lint-sdk/page.ts`)).toEqual([]);
  });

  it('allows a module importing the whole SDK surface from @/shell/sdk', () => {
    expect(errorsOf(`${SRC}/modules/lint-sdk/surface.ts`)).toEqual([]);
  });

  it('rejects a module importing @/shell/peek/usePeek directly', () => {
    expect(ruleIds(`${SRC}/modules/lint-shell/peek.ts`)).toEqual(['no-restricted-imports']);
  });

  it('rejects a value import of a component in manifest.ts', () => {
    expect(ruleIds(`${SRC}/modules/lint-value/manifest.ts`)).toEqual([
      '@typescript-eslint/no-restricted-imports',
    ]);
  });

  it('allows a type import in manifest.ts', () => {
    expect(errorsOf(`${SRC}/modules/lint-type/manifest.ts`)).toEqual([]);
  });

  it('allows lazy(() => import()) in manifest.ts', () => {
    expect(errorsOf(`${SRC}/modules/lint-lazy/manifest.ts`)).toEqual([]);
  });

  it('keeps the setup questions free of the server: the desktop app bundles them (ADR-0130)', () => {
    const setup = `${SRC}/shell/setup`;
    for (const file of ['lint-apply', 'lint-setup', 'lint-shell', 'lint-client']) {
      expect(ruleIds(`${setup}/plan/${file}.ts`), file).toEqual(['no-restricted-imports']);
    }
    expect(ruleIds(`${setup}/plan/screens/lint-apply.ts`)).toEqual(['no-restricted-imports']);
    expect(errorsOf(`${setup}/plan/screens/lint-ok.ts`)).toEqual([]);
    expect(errorsOf(`${setup}/look/parts.ts`)).toEqual([]);
  });

  it('rejects a package importing web or an apps/ path', () => {
    expect(ruleIds('packages/p/lint-app.ts')).toContain('no-restricted-imports');
    expect(ruleIds('packages/p/lint-app-relative.ts')).toContain('no-restricted-imports');
  });

  it('rejects @base-ui and Tailwind imports in modules', () => {
    expect(ruleIds(`${SRC}/modules/lint-ui/base-ui.ts`)).toEqual([
      '@typescript-eslint/no-restricted-imports',
    ]);
    expect(ruleIds(`${SRC}/modules/lint-ui/tailwind.ts`)).toEqual([
      '@typescript-eslint/no-restricted-imports',
    ]);
  });

  it('rejects @base-ui imports in shell and package src files', () => {
    expect(ruleIds(`${SRC}/lint-base-ui.ts`)).toEqual(['@typescript-eslint/no-restricted-imports']);
    expect(ruleIds('packages/p/src/lint-base-ui.ts')).toEqual([
      '@typescript-eslint/no-restricted-imports',
    ]);
  });

  it('allows @base-ui in packages/ui (allowBaseUi opt-out)', () => {
    expect(errorsOf('packages/ui/src/lint-ok-base-ui.ts')).toEqual([]);
  });

  it('keeps the packages-never-import-apps rule firing inside src/', () => {
    expect(ruleIds('packages/p/src/lint-app.ts')).toEqual(['no-restricted-imports']);
  });

  it('rejects @wrapt/ui subpaths in modules but allows the entry', () => {
    expect(ruleIds(`${SRC}/modules/lint-ui/styles.ts`)).toEqual(['no-restricted-imports']);
    expect(errorsOf(`${SRC}/modules/lint-ui/entry.ts`)).toEqual([]);
  });

  it('allows the shell to import @wrapt/ui/styles.css', () => {
    expect(errorsOf(`${SRC}/lint-main-styles.ts`)).toEqual([]);
  });

  it('rejects a plugin web file importing shell internals or the modules barrel', () => {
    expect(ruleIds('plugins/acme/web/lint-shell.ts')).toEqual(['no-restricted-imports']);
    expect(ruleIds('plugins/acme/web/lint-modules.ts')).toEqual(['no-restricted-imports']);
  });

  it('rejects a plugin web file importing a @wrapt/ui subpath', () => {
    expect(ruleIds('plugins/acme/web/lint-ui.ts')).toEqual(['no-restricted-imports']);
  });

  it('rejects a value import of a local component in a plugin manifest.ts', () => {
    expect(ruleIds('plugins/lint-value/web/manifest.ts')).toEqual([
      '@typescript-eslint/no-restricted-imports',
    ]);
  });

  it('allows a plugin consuming the notes.skin contract from the SDK', () => {
    expect(errorsOf('plugins/acme/web/skin.ts')).toEqual([]);
    expect(errorsOf('plugins/acme/web/manifest.ts')).toEqual([]);
    expect(errorsOf('plugins/acme/web/routes/index.ts')).toEqual([]);
  });

  it('rejects an explicit any (typescript-eslint is active)', () => {
    expect(ruleIds(`${SRC}/lint-any.ts`)).toContain('@typescript-eslint/no-explicit-any');
  });

  it('rejects a hook inside a condition', () => {
    expect(ruleIds(`${SRC}/lint-hooks.tsx`)).toContain('react-hooks/rules-of-hooks');
  });

  it('leaves clean fixtures without errors', () => {
    expect(errorsOf('packages/p/ok.ts')).toEqual([]);
    expect(errorsOf(`${SRC}/shell/modules.ts`)).toEqual([]);
  });
});

describe('dependency-cruiser boundary rules', () => {
  let violations: { from: string; to: string; rule: string; severity: string }[];

  beforeAll(async () => {
    const config = await extractDepcruiseConfig(join(webRoot, '.dependency-cruiser.cjs'));
    // The fixture tree is cruised on purpose, so drop the real-tree exclude.
    const options = { ...config.options, baseDir: fixtureRoot };
    delete options.exclude;
    // The tsconfig-paths resolver treats the tsconfig directory as relative to the
    // working directory, so cruise from inside the fixture tree (as the CLI would).
    const previousCwd = process.cwd();
    process.chdir(fixtureRoot);
    let result;
    try {
      result = await cruise(
        ['apps', 'packages', 'plugins'],
        {
          ...options,
          ruleSet: config,
          validate: true,
          tsConfig: { fileName: 'tsconfig.json' },
          cache: false,
        },
        {},
        { tsConfig: extractTSConfig('tsconfig.json') },
      );
    } finally {
      process.chdir(previousCwd);
    }
    if (typeof result.output === 'string') throw new Error('unexpected output');
    violations = result.output.modules.flatMap((m) =>
      m.dependencies.flatMap((d) =>
        (d.rules ?? []).map((r) => ({
          from: m.source,
          to: d.resolved,
          rule: r.name,
          severity: r.severity,
        })),
      ),
    );
  }, 60_000);

  const of = (from: string) => violations.filter((v) => v.from === from);

  it.each([
    ['modules/a -> modules/b (relative)', 'dc-to-module.ts', 'modules/b/x.ts'],
    ['modules/a -> shell/frame (relative)', 'dc-to-shell.ts', 'shell/frame/index.ts'],
    ['modules/a -> router (relative)', 'dc-to-router.ts', 'router.ts'],
    ['modules/a -> routes/__root (relative)', 'dc-to-routes.ts', 'routes/__root.ts'],
    ['modules/a -> the modules barrel', 'dc-to-barrel.ts', 'modules/index.ts'],
    ['modules/a -> shell/peek/usePeek (relative)', 'dc-to-peek.ts', 'shell/peek/usePeek.ts'],
    ['modules/a -> modules/b (dynamic import)', 'dc-dynamic.ts', 'modules/b/x.ts'],
  ])('%s violates module-allowed-targets', (_name, file, target) => {
    expect(of(`${SRC}/modules/a/${file}`)).toEqual([
      {
        from: `${SRC}/modules/a/${file}`,
        to: `${SRC}/${target}`,
        rule: 'module-allowed-targets',
        severity: 'error',
      },
    ]);
  });

  it('allows a module to reach its own files and shell/sdk', () => {
    expect(of(`${SRC}/modules/a/dc-allowed.ts`)).toEqual([]);
    expect(of(`${SRC}/modules/a/dc-sdk-surface.ts`)).toEqual([]);
  });

  it('forbids shell code from reaching into a module (shell-not-into-modules)', () => {
    expect(of(`${SRC}/shell/dc-to-module.ts`)).toEqual([
      {
        from: `${SRC}/shell/dc-to-module.ts`,
        to: `${SRC}/modules/a/routes/page.ts`,
        rule: 'shell-not-into-modules',
        severity: 'error',
      },
    ]);
  });

  describe('plugin web folders (plugins/<id>/web)', () => {
    const PLUGIN = 'plugins/acme/web';
    const byRule = (from: string, rule: string) =>
      violations.filter((v) => v.from === from && v.rule === rule);

    it.each([
      ['plugin -> another plugin (relative)', 'dc-to-zed.ts', 'plugins/zed/web/x.ts'],
      ['plugin -> another plugin (dynamic import)', 'dc-dynamic.ts', 'plugins/zed/web/x.ts'],
      ['plugin -> a first-party module', 'dc-to-module.ts', `${SRC}/modules/b/x.ts`],
      ['plugin -> shell/frame', 'dc-to-shell.ts', `${SRC}/shell/frame/index.ts`],
      ['plugin -> the modules barrel', 'dc-to-barrel.ts', `${SRC}/modules/index.ts`],
      ['plugin -> the router', 'dc-to-router.ts', `${SRC}/router.ts`],
    ])('%s violates plugin-web-allowed-targets', (_name, file, target) => {
      expect(byRule(`${PLUGIN}/${file}`, 'plugin-web-allowed-targets')).toEqual([
        {
          from: `${PLUGIN}/${file}`,
          to: target,
          rule: 'plugin-web-allowed-targets',
          severity: 'error',
        },
      ]);
    });

    it('allows a plugin to reach its own files, shell/sdk and the packages/ui entry', () => {
      expect(of(`${PLUGIN}/dc-allowed.ts`)).toEqual([]);
      expect(of(`${PLUGIN}/skin.ts`)).toEqual([]);
      expect(of(`${PLUGIN}/routes/index.ts`)).toEqual([]);
    });

    it('flags packages/ui internals, Tailwind and @base-ui in a plugin like in a module', () => {
      expect(byRule(`${PLUGIN}/dc-ui-internal.ts`, 'modules-ui-entry-only')).toEqual([
        {
          from: `${PLUGIN}/dc-ui-internal.ts`,
          to: 'packages/ui/src/components/button.tsx',
          rule: 'modules-ui-entry-only',
          severity: 'error',
        },
      ]);
      expect(byRule(`${PLUGIN}/dc-tailwind.ts`, 'no-tailwind-in-source')).toHaveLength(1);
      expect(byRule(`${PLUGIN}/dc-base-ui.ts`, 'base-ui-only-in-ui')).toHaveLength(1);
    });

    it.each([
      ['shell/dc-to-plugin.ts', 'plugins/acme/web/helper.ts'],
      ['shell/dc-to-plugin-dynamic.ts', 'plugins/acme/web/skin.ts'],
      ['modules/a/dc-to-plugin.ts', 'plugins/acme/web/helper.ts'],
    ])('forbids %s from reaching into a plugin (shell-not-into-plugins)', (file, target) => {
      expect(byRule(`${SRC}/${file}`, 'shell-not-into-plugins')).toEqual([
        {
          from: `${SRC}/${file}`,
          to: target,
          rule: 'shell-not-into-plugins',
          severity: 'error',
        },
      ]);
    });

    it('lets only the generated modules/index.ts and routeTree.gen.ts import a plugin', () => {
      expect(of(`${SRC}/modules/index.ts`)).toEqual([]);
      expect(of(`${SRC}/routeTree.gen.ts`)).toEqual([]);
    });

    it('forbids a package from importing a plugin (packages-not-into-app)', () => {
      expect(byRule('packages/p/dc-to-plugin.ts', 'packages-not-into-app')).toEqual([
        {
          from: 'packages/p/dc-to-plugin.ts',
          to: 'plugins/acme/web/helper.ts',
          rule: 'packages-not-into-app',
          severity: 'error',
        },
      ]);
    });
  });

  it('allows shell/modules.ts to import the modules barrel', () => {
    expect(of(`${SRC}/shell/modules.ts`)).toEqual([]);
  });

  it('forbids a package from dynamically importing apps/web (packages-not-into-app)', () => {
    expect(of('packages/p/dc-dynamic.ts')).toEqual([
      {
        from: 'packages/p/dc-dynamic.ts',
        to: `${SRC}/router.ts`,
        rule: 'packages-not-into-app',
        severity: 'error',
      },
    ]);
  });

  const byRule = (from: string, rule: string) =>
    violations.filter((v) => v.from === from && v.rule === rule);

  it('base-ui-only-in-ui flags modules and non-ui packages, not packages/ui', () => {
    expect(byRule(`${SRC}/modules/a/dc-base-ui.ts`, 'base-ui-only-in-ui')).toHaveLength(1);
    expect(byRule('packages/p/src/dc-base-ui.ts', 'base-ui-only-in-ui')).toHaveLength(1);
    expect(byRule('packages/ui/src/dc-base-ui.ts', 'base-ui-only-in-ui')).toEqual([]);
  });

  it('modules-ui-entry-only flags packages/ui internals, not the entry', () => {
    expect(byRule(`${SRC}/modules/a/dc-ui-internal.ts`, 'modules-ui-entry-only')).toEqual([
      {
        from: `${SRC}/modules/a/dc-ui-internal.ts`,
        to: 'packages/ui/src/components/button.tsx',
        rule: 'modules-ui-entry-only',
        severity: 'error',
      },
    ]);
    expect(of(`${SRC}/modules/a/dc-ui-entry.ts`)).toEqual([]);
  });

  it('no-tailwind-in-source flags app and package sources, not packages/ui', () => {
    expect(byRule(`${SRC}/modules/a/dc-tailwind.ts`, 'no-tailwind-in-source')).toHaveLength(1);
    expect(byRule('packages/p/src/dc-tailwind.ts', 'no-tailwind-in-source')).toHaveLength(1);
    expect(byRule('packages/ui/src/dc-tailwind.ts', 'no-tailwind-in-source')).toEqual([]);
  });

  it('excludes build output such as storybook-static from the cruise', async () => {
    const config = await extractDepcruiseConfig(join(webRoot, '.dependency-cruiser.cjs'));
    const exclude = config.options?.exclude as { path: string[] };
    const re = new RegExp(exclude.path.join('|'));
    for (const p of [
      'packages/ui/storybook-static/x.js',
      'apps/web/dist/a.js',
      'apps/web/coverage/a.js',
      'apps/web/reports/a.js',
      'apps/web/scripts/fixtures/boundaries/apps/web/src/router.ts',
    ]) {
      expect(re.test(p), p).toBe(true);
    }
    expect(re.test('apps/web/src/modules/a/x.ts')).toBe(false);
    expect(re.test('node_modules/.pnpm/tailwindcss@4/node_modules/tailwindcss/dist/lib.js')).toBe(
      false,
    );
  });

  it('reports no other error violations', () => {
    const unexpected = violations.filter(
      (v) => v.severity === 'error' && !/\/dc-/.test(v.from) && !/lint-/.test(v.from),
    );
    expect(unexpected).toEqual([]);
  });
});

describe('packages-not-into-app in the real invocation shape', () => {
  // `pnpm depcruise` runs from apps/web with the arguments of the package.json script; the
  // config's baseDir (the repository root) makes every reported path repository-relative, so an
  // app-root file such as router-generator.config.ts is reported as apps/web/....
  let temp: string;
  let violations: { from: string; to: string; rule: string }[];
  let reported: string[];

  const scriptArgs = () => {
    const pkg = JSON.parse(readFileSync(join(webRoot, 'package.json'), 'utf8')) as {
      scripts: Record<string, string>;
    };
    const match = /^depcruise (.+) --config \S+$/.exec(pkg.scripts.depcruise ?? '');
    if (!match?.[1]) throw new Error('unexpected depcruise script');
    return match[1].split(' ');
  };

  beforeAll(async () => {
    temp = mkdtempSync(join(tmpdir(), 'depcruise-shape-'));
    const web = join(temp, 'apps/web');
    mkdirSync(join(web, 'src'), { recursive: true });
    mkdirSync(join(web, 'scripts'), { recursive: true });
    mkdirSync(join(temp, 'packages/config'), { recursive: true });
    mkdirSync(join(temp, 'plugins/p/web'), { recursive: true });
    cpSync(join(webRoot, '.dependency-cruiser.cjs'), join(web, '.dependency-cruiser.cjs'));
    cpSync(join(webRoot, 'tsconfig.app.json'), join(web, 'tsconfig.app.json'));
    symlinkSync(join(webRoot, 'node_modules'), join(web, 'node_modules'));
    writeFileSync(join(web, 'router-generator.config.ts'), 'export const config = 1;\n');
    writeFileSync(join(web, 'scripts/helper.ts'), 'export const helper = 1;\n');
    writeFileSync(join(web, 'src/router.ts'), 'export const router = 1;\n');
    writeFileSync(join(temp, 'plugins/p/web/ok.ts'), 'export const ok = 1;\n');
    writeFileSync(
      join(temp, 'packages/config/x.js'),
      [
        "import { helper } from '../../apps/web/scripts/helper';",
        "import { router } from '../../apps/web/src/router';",
        "export const load = () => import('../../apps/web/router-generator.config.ts');",
        'export const both = [helper, router];',
        '',
      ].join('\n'),
    );
    const config = await extractDepcruiseConfig(join(web, '.dependency-cruiser.cjs'));
    const previousCwd = process.cwd();
    process.chdir(web);
    let result;
    try {
      result = await cruise(
        scriptArgs(),
        { ...config.options, ruleSet: config, validate: true, cache: false },
        {},
        { tsConfig: extractTSConfig('tsconfig.app.json') },
      );
    } finally {
      process.chdir(previousCwd);
    }
    if (typeof result.output === 'string') throw new Error('unexpected output');
    reported = result.output.modules.map((m) => m.source);
    violations = result.output.modules.flatMap((m) =>
      m.dependencies.flatMap((d) =>
        (d.rules ?? []).map((r) => ({ from: m.source, to: d.resolved, rule: r.name })),
      ),
    );
  }, 60_000);

  afterAll(() => {
    rmSync(temp, { recursive: true, force: true });
  });

  it('cruises the plugins folder too: the depcruise script lists it', () => {
    expect(scriptArgs()).toContain('plugins');
    expect(reported).toContain('plugins/p/web/ok.ts');
  });

  it('flags the app-root file, the scripts file and the src file', () => {
    expect(violations.sort((a, b) => a.to.localeCompare(b.to))).toEqual(
      [
        'apps/web/router-generator.config.ts',
        'apps/web/scripts/helper.ts',
        'apps/web/src/router.ts',
      ].map((to) => ({ from: 'packages/config/x.js', to, rule: 'packages-not-into-app' })),
    );
  });

  it('reports repository-relative paths only', () => {
    const local = reported.filter((p) => /^(?:\.\.\/)*(?:apps|packages|src|scripts)\b/.test(p));
    expect(local.sort()).toEqual([
      'apps/web/router-generator.config.ts',
      'apps/web/scripts/helper.ts',
      'apps/web/src/router.ts',
      'packages/config/x.js',
    ]);
  });
});

/** Runs a pnpm script of the app and fails with its output, so CI shows which file and rule. */
function pnpmScript(script: string): void {
  try {
    execFileSync('pnpm', [script], { cwd: webRoot, stdio: 'pipe', encoding: 'utf8' });
  } catch (error) {
    const { stdout = '', stderr = '' } = error as { stdout?: string; stderr?: string };
    throw new Error(`pnpm ${script} failed:\n${stdout}${stderr}`);
  }
}

describe('the real tree', () => {
  // A child process, like the depcruise check: the typed lint of the whole app no longer fits in
  // the test worker's heap next to the fixture lints above (it ran out of memory on CI).
  // Skipped in CI: the `checks` job runs `pnpm lint` on the same tree (this test took 293 s in
  // unit 4/4 on 2026-12-01). It still runs locally.
  it.skipIf(process.env.CI === 'true')(
    'passes ESLint without errors or warnings (pnpm lint exits 0)',
    () => {
      expect(() => {
        pnpmScript('lint');
      }).not.toThrow();
      // 10 minutes: the typed lint of the whole app takes 3.5-5 minutes on a busy shared runner
      // and timed out at 5 (2026-11-23, PRs 352, 353 and 359).
    },
    600_000,
  );

  it('passes dependency-cruiser (pnpm depcruise exits 0)', () => {
    expect(() => {
      pnpmScript('depcruise');
    }).not.toThrow();
  }, 120_000);
});
