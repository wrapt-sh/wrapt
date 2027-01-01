// Which test suites a change can affect. Node built-ins only.
//
// An unknown path turns every suite on: only a path listed here can switch one off. When a test
// starts to read a file from the other side of the repository, `scope.test.mjs` fails until the
// path is listed for both suites.

export const SUITES = ['rust', 'web', 'selfhost', 'thread'];

const RUST = ['rust'];
const WEB = ['web'];
const BOTH = ['rust', 'web'];

// First match wins. A path that ends in `/` matches everything below it; any other path matches
// one file; a RegExp is tested against the whole path.
const RULES = [
  // Frontend files that Rust tests or `include_str!` read.
  ['apps/web/security-headers.json', BOTH],
  ['apps/web/vite.config.ts', BOTH],
  ['apps/web/src/shell/registry.ts', BOTH],
  ['apps/web/src/modules/crm/types.ts', BOTH],
  [/^apps\/web\/src\/modules\/crm\/components\/(CompanyProfile|DealCard|MergeDialog)\.tsx$/, BOTH],
  ['apps/desktop/', BOTH],
  ['packages/editor/fixtures/', BOTH],
  ['packages/editor/schema/', BOTH],
  ['packages/editor/src/provider/wire-roles.json', BOTH],

  // Backend files that the frontend's scripts or tests read.
  ['crates/apps/server/openapi.json', BOTH],
  ['crates/fixtures/widgets/openapi.json', BOTH],
  ['crates/platform/core/testdata/', BOTH],
  ['crates/platform/core/tests/fixtures/', BOTH],
  ['crates/platform/doc-format/tests/fixtures/', BOTH],
  ['crates/platform/identity/src/web/', BOTH],
  ['crates/platform/realtime/ws-schema.json', BOTH],
  ['crates/modules/tasks/api/src/dto.rs', BOTH],
  // The web app's module list and its build without plugins follow the manifests.
  [/^crates\/.+\/wrapt-plugin\.json$/, BOTH],

  ['apps/web/', WEB],
  ['packages/', WEB],

  ['crates/', RUST],
  ['xtask/', RUST],
  ['workspace-hack/', RUST],
  ['Cargo.toml', RUST],
  ['Cargo.lock', RUST],
  ['rust-toolchain.toml', RUST],
  ['.cargo/', RUST],
  ['.config/', RUST],
  ['clippy.toml', RUST],
  ['deny.toml', RUST],
  ['config/', RUST],
  ['images/', RUST],

  // Exported event schemas: `drift` regenerates them and tests include them.
  ['docs/events/', RUST],
  ['docs/self-hosting.md', RUST], // a test runs the SQL of the guide
  ['docs/', []],
  [/^[A-Z]+\.md$/, []],

  // Read by both sides, and in neither image (their .dockerignore files list what goes in). The few
  // files here that the image workflows do use are in the two lists below.
  ['dev/test-legs/', RUST],
  ['dev/', BOTH],
  ['.github/', BOTH],
  ['plugins.lock', BOTH],
];

// What the release build of the server image depends on besides our own code: packaging, dependencies
// and the toolchain. A change here makes the self-host check compile that release build; any other
// change boots the stack from a debug build. These are also the push `paths` of
// selfhost-boot.yml, because only such a change makes its Docker layer cache on `main` stale.
export const RELEASE_PATHS = [
  'images/harness/**',
  '**/Cargo.toml',
  'Cargo.lock',
  'rust-toolchain.toml',
  '.github/workflows/selfhost-boot.yml',
];

// The inputs of selfhost-boot.yml, and those of images-thread.yml: the `paths` of its push trigger.
// `ci-tiers.test.mjs` compares the lists with the triggers. They come on top of the rules above.
export const SELFHOST_PATHS = [
  ...RELEASE_PATHS,
  'compose.selfhost.yaml',
  '.env.selfhost.example',
  'crates/apps/cli/src/server.rs',
  'crates/apps/server/**',
  'crates/platform/identity/**',
  'crates/platform/http/**',
  'crates/services/files/**',
  // The terminal: the program the server starts, and who may open one.
  'crates/sandbox/gateway/**',
  'crates/services/console/**',
  'crates/apps/app/**',
  'config/**',
  'dev/selfhost-boot-check.sh',
  'dev/selfhost-runner-link-check.sh',
  'dev/selfhost-caddy-check.sh',
  'dev/image-check.sh',
  'dev/upgrade-check.sh',
  'dev/selfhost-kept-check.sh',
  'dev/selfhost-terminal-check.sh',
  // The upgrade from the newest release (its job `upgrade`).
  '**/migrations/**',
  'xtask/src/release_contents.rs',
  // What makes the web app without plugins; the image has to contain everything it reads.
  'apps/web/scripts/**',
  // What the workflow itself runs; a test compares this list with its steps.
  'dev/ci-scope/image-sources.mjs',
  '.github/actions/rust-deps/**',
  '.github/actions/docker-as-installed/**',
  '.github/scripts/use-lld.sh',
  'images/thread/tests/cases/u-52-notices.sh',
  'dev/licences/**',
  'LICENSE',
  'NOTICE',
  'THIRD_PARTY_NOTICES.md',
  '**/THIRD_PARTY_NOTICES.md',
];

export const THREAD_PATHS = [
  'images/thread/**',
  'sdks/agent-plugin/**',
  'sdks/plugin-sdk/**',
  'sdks/runner-api/**',
  'sdks/runner-sdk/**',
  'Cargo.toml',
  'Cargo.lock',
  'rust-toolchain.toml',
  '.cargo/**',
  '.config/**',
  'crates/**',
  'compose.selfhost.yaml',
  '.env.selfhost.example',
  'workspace-hack/**',
  'xtask/Cargo.toml',
  '.github/workflows/images-thread.yml',
  '.github/actions/thread-image-scan/**',
  'dev/licences/**',
  'LICENSE',
  'NOTICE',
  'THIRD_PARTY_NOTICES.md',
  'LICENSES/**',
];

// The forms the lists above use: `dir/**`, `**/dir/**`, `**/name` and a plain path.
function globMatches(glob, path) {
  if (glob.startsWith('**/') && glob.endsWith('/**')) return path.includes(glob.slice(2, -2));
  if (glob.endsWith('/**')) return path.startsWith(glob.slice(0, -2));
  if (glob.startsWith('**/')) return path === glob.slice(3) || path.endsWith(glob.slice(2));
  return path === glob;
}

const matches = (pattern, path) => {
  if (pattern instanceof RegExp) return pattern.test(path);
  return pattern.endsWith('/') ? path.startsWith(pattern) : path === pattern;
};

/**
 * The suites one changed path can affect: those of its rule, or every one when no rule knows it.
 * `scopeOf` adds the image suites of a known path from the two lists above.
 */
export function suitesOf(path) {
  const rule = RULES.find(([pattern]) => matches(pattern, path));
  return rule ? rule[1] : SUITES;
}

/** `{ rust, web, selfhost, thread }` for a list of changed paths. */
export function scopeOf(paths) {
  const on = new Set(paths.flatMap(suitesOf));
  return {
    rust: on.has('rust'),
    web: on.has('web'),
    selfhost: on.has('selfhost') || paths.some((p) => SELFHOST_PATHS.some((g) => globMatches(g, p))),
    thread: on.has('thread') || paths.some((p) => THREAD_PATHS.some((g) => globMatches(g, p))),
  };
}

/** Whether the self-host check has to compile the release build for these changed paths. */
export const needsRelease = (paths) => paths.some((p) => RELEASE_PATHS.some((g) => globMatches(g, p)));

export const everything = () => Object.fromEntries(SUITES.map((s) => [s, true]));
