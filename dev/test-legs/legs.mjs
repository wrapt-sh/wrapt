// Test legs for the CI build. Node built-ins only.
//   cargo metadata --no-deps --format-version 1 --locked | node dev/test-legs/legs.mjs args <leg>
//       one line of cargo selection arguments for `cargo nextest archive`
//   cargo metadata ... | node dev/test-legs/legs.mjs core
//       the same for the build without our plugins: wrapt-app, the programs made of it and the
//       plugins that are tested in it
//   node dev/test-legs/legs.mjs names           the leg names, one per line
// Any validation error goes to stderr with exit 1, so a stale configuration fails loudly.
import { readFileSync } from 'node:fs';
import { relative } from 'node:path';
import { fileURLToPath } from 'node:url';

// Plan 2026-12-02-ci-test-binaries D5 "As measured". `modules` takes every package no other leg
// names. wrapt-app's test targets are split over the app legs; `rest` makes app-3 take every
// target no other leg names, so a new test group is never lost. app-3 also builds wrapt-cli: the
// `wrapt` binary must be in the same archive (wrapt-app's instance/cli.rs runs it via WRAPT_CLI_BIN).
// Every package that depends on wrapt-app (today wrapt-server and wrapt-worker) is built by app-3
// too (`dependents`): left in `modules` it built the wrapt-app graph a second time, which made
// `modules` the slowest leg by 7 minutes in run 46847807553 (plan D5 "As measured").
// wrapt-gateway and wrapt-sandbox tests run the wrapt-threadd binary, so they share the platform leg
// with it (all three are under crates/sandbox/).
export const LEGS = [
  { name: 'app-1', kind: 'app', tests: ['api', 'mcp', 'privacy', 'threads', 'web'] },
  { name: 'app-2', kind: 'app', tests: ['analytics', 'auth', 'integrations', 'modules', 'plugins'] },
  { name: 'app-3', kind: 'app', tests: ['instance'], rest: true, lib: true, extra: ['wrapt-cli'], dependents: true },
  { name: 'platform', kind: 'path', paths: ['crates/platform/', 'crates/sandbox/', 'sdks/', 'xtask', 'crates/fixtures/'] },
  {
    name: 'services',
    kind: 'path',
    paths: ['crates/services/', 'crates/modules/threads/', 'crates/modules/analytics/', 'crates/modules/crm/', 'crates/modules/loops/'],
  },
  { name: 'modules', kind: 'rest' },
];

const APP = 'wrapt-app';
const fail = (msg) => {
  throw new Error(msg);
};

export const legNames = () => LEGS.map((l) => l.name);

const relDir = (metadata, p) => {
  const dir = p.manifest_path.replace(/[\\/]Cargo\.toml$/, '');
  return relative(metadata.workspace_root, dir).split('\\').join('/');
};
const slash = (s) => (s.endsWith('/') ? s : `${s}/`);
const byName = (a, b) => (a < b ? -1 : a > b ? 1 : 0);
const testTargets = (p) => p.targets.filter((t) => t.kind.includes('test')).map((t) => t.name);

function validateConfig(metadata) {
  const app = metadata.packages.find((p) => p.name === APP) ?? fail(`package ${APP} not found`);
  const have = new Set(testTargets(app));
  const seen = new Map();
  for (const l of LEGS.filter((x) => x.kind === 'app')) {
    if (l.extra && !l.lib) fail(`leg ${l.name} names extra packages but does not take ${APP}'s lib`);
    if (l.dependents && !l.lib) fail(`leg ${l.name} takes dependents but does not take ${APP}'s lib`);
    for (const t of l.tests) {
      if (!have.has(t)) fail(`leg ${l.name}: ${APP} has no test target "${t}" (stale leg configuration)`);
      if (seen.has(t)) fail(`${APP} test target "${t}" is named in legs ${seen.get(t)} and ${l.name}`);
      seen.set(t, l.name);
    }
  }
  if (LEGS.filter((l) => l.dependents).length > 1) fail('at most one app leg may take the packages that depend on ' + APP + ' (dependents)');
  if (LEGS.some((l) => l.dependents && l.kind !== 'app')) fail('only an app leg may take dependents');
  if (LEGS.filter((l) => l.rest && l.kind === 'app').length !== 1) fail('exactly one app leg must take the remaining test targets');
  return app;
}

/** The packages and, for app legs, the selected targets of every leg. */
function plan(metadata) {
  const app = validateConfig(metadata);
  const named = new Set(LEGS.filter((l) => l.kind === 'app').flatMap((l) => l.tests));
  const appTests = (l) => [...new Set([...l.tests, ...(l.rest ? testTargets(app).filter((t) => !named.has(t)) : [])])].sort();
  const out = {};
  const taken = new Map();
  const claim = (leg, name) => {
    if (taken.has(name)) fail(`package ${name} matches legs ${taken.get(name)} and ${leg}`);
    taken.set(name, leg);
  };
  for (const l of LEGS) {
    if (l.kind === 'app') {
      const extra = [...(l.extra ?? [])];
      for (const e of extra) if (!metadata.packages.some((p) => p.name === e)) fail(`leg ${l.name}: package ${e} not found`);
      if (l.dependents) {
        for (const p of metadata.packages) {
          if (p.name !== APP && (p.dependencies ?? []).some((d) => d.name === APP) && !extra.includes(p.name)) extra.push(p.name);
        }
      }
      for (const e of extra) {
        // `--test <name>` selects that target of wrapt-app too; another app leg must not build it twice.
        for (const t of testTargets(metadata.packages.find((p) => p.name === e))) {
          if (named.has(t) && !l.tests.includes(t)) {
            fail(`leg ${l.name}: package ${e} has test target "${t}", the name of a ${APP} test target that another app leg builds`);
          }
        }
        claim(l.name, e);
      }
      out[l.name] = { packages: [APP, ...extra].sort(byName), tests: appTests(l), members: extra, leg: l };
    }
  }
  for (const l of LEGS.filter((x) => x.kind === 'path')) {
    const pkgs = [];
    for (const p of metadata.packages) {
      if (p.name === APP || (taken.has(p.name) && LEGS.find((x) => x.name === taken.get(p.name)).kind === 'app')) continue;
      const rel = `${relDir(metadata, p)}/`;
      if (l.paths.some((pre) => rel.startsWith(slash(pre)))) {
        claim(l.name, p.name);
        pkgs.push(p.name);
      }
    }
    if (!pkgs.length) fail(`leg ${l.name}: no package matches ${l.paths.join(', ')}`);
    out[l.name] = { packages: pkgs.sort(byName), leg: l };
  }
  const rest = LEGS.find((l) => l.kind === 'rest');
  out[rest.name] = {
    packages: metadata.packages.map((p) => p.name).filter((n) => n !== APP && !taken.has(n)).sort(byName),
    leg: rest,
  };
  if (!out[rest.name].packages.length) fail(`leg ${rest.name}: no package left`);
  return out;
}

/** {leg: [package names]}; wrapt-app is in each app leg. */
export function assign(metadata) {
  return Object.fromEntries(Object.entries(plan(metadata)).map(([k, v]) => [k, v.packages]));
}

const hasTestBin = (p) => p.targets.some((t) => t.kind.includes('bin') && t.test);

function features(metadata, packages, selected) {
  const out = new Set();
  for (const p of metadata.packages) {
    if (!packages.includes(p.name)) continue;
    for (const t of p.targets) {
      if (selected && !selected(p, t)) continue;
      for (const f of t['required-features'] ?? []) out.add(`${p.name}/${f}`);
    }
  }
  return out.size ? ['--features', [...out].sort().join(',')] : [];
}

/** One line of `cargo nextest archive` selection arguments for a leg. */
export function legArgs(metadata, name) {
  const leg = LEGS.find((l) => l.name === name) ?? fail(`unknown leg "${name}" (known: ${legNames().join(', ')})`);
  const all = plan(metadata);
  const { packages, tests } = all[leg.name];
  const args = [];
  if (leg.kind === 'app') {
    args.push(...packages.flatMap((p) => ['-p', p]));
    const pkgs = metadata.packages.filter((p) => packages.includes(p.name));
    if (leg.lib) args.push('--lib');
    if (leg.lib && pkgs.some(hasTestBin)) args.push('--bins');
    const cli = all[leg.name].members.flatMap((e) => testTargets(metadata.packages.find((p) => p.name === e)));
    const wanted = [...new Set([...tests, ...cli])].sort();
    for (const t of wanted) args.push('--test', t);
    args.push(
      ...features(metadata, packages, (p, t) =>
        p.name === APP ? t.kind.includes('test') && tests.includes(t.name) || (leg.lib && t.kind.includes('lib')) : true,
      ),
    );
  } else if (leg.kind === 'path') {
    args.push(...packages.flatMap((p) => ['-p', p]), ...features(metadata, packages));
  } else {
    const others = Object.entries(all).filter(([k]) => k !== leg.name).flatMap(([, v]) => v.packages);
    const excluded = [...new Set(others)].sort(byName);
    args.push('--workspace', ...excluded.flatMap((p) => ['--exclude', p]), ...features(metadata, packages));
  }
  return args.join(' ');
}

const PLUGINS = 'bundled-plugins';

/**
 * One line of `cargo nextest archive` selection arguments for the core build: the packages that
 * have the feature `bundled-plugins`, without it, and the packages whose tests run a server of the
 * core. The core build is what a release ships, and it is the same code as the build with every
 * plugin in all other packages.
 */
export function coreArgs(metadata) {
  const packages = metadata.packages.filter((p) => PLUGINS in (p.features ?? {})).map((p) => p.name).sort(byName);
  for (const p of metadata.packages) {
    const app = (p.dependencies ?? []).find((d) => d.name === APP && (d.kind ?? null) === null);
    if (app && (!packages.includes(p.name) || app.uses_default_features)) {
      fail(`${p.name} depends on ${APP}: it needs a feature "${PLUGINS}" and default-features = false`);
    }
  }
  if (!packages.includes(APP)) fail(`${APP} has no feature "${PLUGINS}"`);
  const ofTheCore = (d) => d.name === APP && d.kind === 'dev' && d.uses_default_features === false;
  for (const p of metadata.packages) {
    if (!packages.includes(p.name) && (p.dependencies ?? []).some(ofTheCore)) packages.push(p.name);
  }
  packages.sort(byName);
  return [...packages.flatMap((p) => ['-p', p]), '--no-default-features', '--lib', '--bins', '--tests'].join(' ');
}

function main(argv) {
  const [cmd, leg] = argv;
  if (cmd === 'core') return `${coreArgs(JSON.parse(readFileSync(0, 'utf8')))}\n`;
  if (cmd === 'names') return `${legNames().join('\n')}\n`;
  if (cmd === 'args' && leg) return `${legArgs(JSON.parse(readFileSync(0, 'utf8')), leg)}\n`;
  return fail('usage: legs.mjs names | legs.mjs args <leg> | legs.mjs core  (cargo metadata JSON on stdin)');
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  try {
    process.stdout.write(main(process.argv.slice(2)));
  } catch (e) {
    console.error(`legs: ${e.message}`);
    process.exit(1);
  }
}
