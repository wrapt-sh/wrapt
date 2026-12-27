import { spawnSync } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { afterAll, describe, expect, it } from 'vitest';
import { checkText, shouldScan } from './check-colors.ts';

const SCRIPT = join(import.meta.dirname, 'check-colors.ts');
const FIXTURES = join(import.meta.dirname, 'fixtures', 'colors');

const rules = (file: string, text: string): string[] =>
  checkText(file, text).findings.map((f) => f.rule);

describe('rule 1: hex literals', () => {
  it.each([
    ['a.ts', "export const c = '#fff';"],
    ['a.ts', 'export const c = "#5E6AD2";'],
    ['a.ts', 'export const c = `#5e6ad280`;'],
    ['a.tsx', 'export const A = () => <div className="bg-[#fff]" />;'],
    ['a.tsx', 'export const A = () => <div className="text-[#abcd]" />;'],
    ['a.css', '.a { color: #fff; }'],
    ['a.css', '.a { background: #5e6ad2 }'],
    ['a.css', '.a{background:#cafe}'],
    ['a.css', '#cafe { color: #fff; }'],
    ['a.css', '.a { &:hover { color: #fff } }'],
    ['a.css', '@media (min-width: 1px) { .a { border: 1px solid #abc } }'],
    ['a.html', '<div style="color:#fff"></div>'],
    ['a.html', '<meta name="theme-color" content="#101113" />'],
    ['a.js', "const c = '#abcdef';"],
  ])('flags %s: %s', (file, text) => {
    expect(rules(file, text)).toContain('hex');
  });

  it.each([
    ['a.css', '#root { display: block; }'],
    ['a.css', '#app > .x { top: 0 }'],
    ['a.css', '#bad-state {}'],
    ['a.css', '#cafe { display: block; }'],
    ['a.css', '#face, #dead:hover > #beef { top: 0 }'],
    ['a.css', '.a { &:hover #cafe { top: 0 } }'],
    ['a.html', '<p>&#123;braces&#125;</p>'],
    ['a.html', '<a href="#section">go</a>'],
    ['a.tsx', 'export const A = () => <a href="#section">go</a>;'],
    ['a.html', '<svg><use href="#icon" /></svg>'],
    ['a.css', '.a { fill: url(#abc); }'],
    ['a.ts', 'class A { #add = 1; get() { return this.#add; } }'],
    ['a.ts', "export const n = 'item #1234567';"],
  ])('allows %s: %s', (file, text) => {
    expect(rules(file, text)).toEqual([]);
  });

  it('ignores hex-looking text in comments', () => {
    expect(rules('a.ts', '// see PR #412\nexport const a = 1;')).toEqual([]);
    expect(rules('a.ts', '/* see PR #412 and #fff */\nexport const a = 1;')).toEqual([]);
    expect(rules('a.css', '/* #fff is the old value */\n.a { top: 0 }')).toEqual([]);
    expect(rules('a.html', '<!-- see PR #412, #fff -->\n<p>x</p>')).toEqual([]);
    expect(rules('a.tsx', '{/* #fff */}\nexport const a = 1;')).toEqual([]);
  });

  it('does not treat // inside a string as a comment', () => {
    expect(rules('a.ts', "const u = 'https://x.example'; const c = '#fff';")).toEqual(['hex']);
  });
});

describe('rule 2: colour functions', () => {
  it.each([
    ['a.css', '.a { color: rgb(1, 2, 3); }'],
    ['a.css', '.a { color: rgba(1, 2, 3, .5); }'],
    ['a.css', '.a { color: hsl(10 20% 30%); }'],
    ['a.css', '.a { color: hsla(10, 20%, 30%, .5); }'],
    ['a.css', '.a { color: hwb(10 20% 30%); }'],
    ['a.css', '.a { color: lab(50% 10 10); }'],
    ['a.css', '.a { color: lch(50% 10 10); }'],
    ['a.css', '.a { color: oklab(0.5 0.1 0.1); }'],
    ['a.css', '.a { color: oklch(0.6 0.13 45); }'],
    ['a.css', '.a { color: color(display-p3 1 0 0); }'],
    ['a.ts', "export const c = 'rgb(1 2 3)';"],
    ['a.tsx', 'export const A = () => <div className="text-[rgb(1_2_3)]" />;'],
    ['a.css', '.a { color: color-mix(in oklab, red 20%, blue); }'],
    ['a.css', '.a { color: color-mix(in oklab, #fff 20%, var(--x)); }'],
    ['a.html', '<div style="color: oklch(0.6 0.1 20)"></div>'],
  ])('flags %s: %s', (file, text) => {
    expect(rules(file, text).length).toBeGreaterThan(0);
  });

  it('allows color-mix over var(), percentages, colour spaces and keywords', () => {
    expect(
      rules(
        'a.css',
        '.a { box-shadow: 0 0 0 3px color-mix(in oklab, var(--accent) 22%, transparent); }',
      ),
    ).toEqual([]);
    expect(rules('a.css', '.a { color: color-mix(in srgb, var(--a) 40%, var(--b)); }')).toEqual([]);
    expect(
      rules('a.ts', "export const s = 'color-mix(in oklab, var(--accent) 22%, currentColor)';"),
    ).toEqual([]);
  });

  it('does not flag function names that merely contain a colour function name', () => {
    expect(rules('a.ts', "export const s = 'tint-rgb(1) my-hsl(2)';")).toEqual([]);
  });
});

describe('rule 3: named colours in CSS declarations', () => {
  it.each([
    '.a { color: white; }',
    '.a { border: 1px solid red; }',
    '.a { box-shadow: 0 0 0 1px black; }',
    '.a { background: linear-gradient(to right, red, blue); }',
    '.a { --x: red; }',
    '.a { outline: 2px dashed rebeccapurple !important; }',
    '.a {\n  border-color: Tomato;\n}',
  ])('flags %s', (text) => {
    expect(rules('a.css', text)).toContain('css-named-colour');
  });

  it.each([
    '.a { color: var(--fg); }',
    '.a { color: transparent; border-color: currentColor; background: none; }',
    '.a { color: inherit; fill: initial; stroke: unset; outline-color: revert; }',
    '.a { color: var(--fg-red-ish); }',
    '.a { color: var(--fg, var(--fg-red-ish)); }',
    '.red { top: 0 }',
    '.a:hover .red, #red { top: 0 }',
    '.a { font-family: "Tan", sans-serif; }',
    '.a { width: calc(tan(45deg) * 1px); }',
    '.a { background: url(red.png); }',
    '.a { content: "red"; }',
    '@media (prefers-color-scheme: dark) { .a { top: 0 } }',
    '@import "tailwindcss";',
  ])('allows %s', (text) => {
    expect(rules('a.css', text)).toEqual([]);
  });

  it('flags named colours in <style> blocks and style attributes of HTML', () => {
    expect(rules('a.html', '<style>.a { border: 1px solid red }</style>')).toContain(
      'css-named-colour',
    );
    expect(rules('a.html', '<div style="color: red"></div>')).toContain('css-named-colour');
    expect(rules('a.html', '<p>red alert</p>')).toEqual([]);
  });
});

describe('rule 4: Tailwind arbitrary colour values', () => {
  it.each([
    'bg-[red]',
    'text-[white]',
    'border-[color:red]',
    '[--x:red]',
    'fill-[black]',
    'hover:bg-[red]',
    'dark:text-[white]',
    'stroke-[blue]',
    'ring-[gold]',
    'border-t-[red]',
    'shadow-[0_0_0_1px_black]',
    'bg-[color:red]',
  ])('flags %s', (cls) => {
    const tsx = `export const A = () => <div className="${cls}" />;`;
    expect(rules('a.tsx', tsx)).toContain('arbitrary-colour');
    expect(rules('a.html', `<div class="${cls}"></div>`)).toContain('arbitrary-colour');
  });

  it.each([
    'bg-[var(--surface)]',
    'bg-(--surface)',
    'text-[length:12px]',
    'w-[calc(100%-2px)]',
    'grid-cols-[1fr_2fr]',
    'data-[tone=red]:bg-surface',
    'content-["red"]',
    'font-[Tan]',
    '[&_.red]:p-1',
    'bg-[url(red.png)]',
    'shadow-[0_0_0_1px_var(--line)]',
    'border-[var(--line-2)]',
  ])('allows %s', (cls) => {
    expect(rules('a.tsx', `export const A = () => <div className="${cls}" />;`)).toEqual([]);
  });
});

describe('rule 5: named colours for colour keys in TS, TSX, JS and HTML', () => {
  it.each([
    ["export const s = { color: 'red' };"],
    ['export const A = () => <div style={{ color: "red" }} />;'],
    ["export const s = { backgroundColor: 'white' };"],
    ["export const s = { borderColor: 'blue' };"],
    ["export const s = { borderTopColor: 'blue' };"],
    ["export const s = { background: 'black' };"],
    ["export const s = { outlineColor: 'gold' };"],
    ["export const s = { caretColor: 'gold', accentColor: 'pink' };"],
    ["export const s = { textDecorationColor: 'gold' };"],
    ["export const s = { stopColor: 'gold', floodColor: 'gold', lightingColor: 'gold' };"],
    ['export const A = () => <circle fill="red" />;'],
    ['export const A = () => <circle stroke="red" />;'],
    ['export const A = () => <stop stop-color="white" />;'],
    ['export const A = () => <circle fill={"red"} />;'],
    ["export const s = { border: '1px solid red' };"],
    ["export const s = { boxShadow: '0 0 0 1px black' };"],
  ])('flags %s', (text) => {
    expect(rules('a.tsx', text)).toContain('colour-key');
  });

  it('flags HTML and JS attributes', () => {
    expect(rules('a.html', '<circle fill="red"></circle>')).toContain('colour-key');
    expect(rules('a.html', '<stop stop-color="white"></stop>')).toContain('colour-key');
    expect(rules('a.js', "el.style = { color: 'red' };")).toContain('colour-key');
  });

  it.each([
    ["export const s = { color: 'var(--fg)' };"],
    ["export const s = { color: 'currentColor', fill: 'none', stroke: 'transparent' };"],
    ['export const A = () => <circle fill="currentColor" stroke="none" />;'],
    ['export const A = () => <circle fill="var(--fg)" />;'],
    ["export const s = { background: 'var(--bg)', border: '1px solid var(--line)' };"],
    ['export const A = () => <p>red alert</p>;'],
    ["export const t = 'the word red in a sentence';"],
    ['export const levels = { red: 1, green: 2 };'],
    ["export const s = { colorScheme: 'light' };"],
  ])('allows %s', (text) => {
    expect(rules('a.tsx', text)).toEqual([]);
  });
});

describe('positions and the ignore comment', () => {
  it('reports 1-based line and column', () => {
    const { findings } = checkText('a.ts', "export const a = 1;\nexport const c = '#fff';\n");
    expect(findings).toHaveLength(1);
    expect(findings[0]).toMatchObject({ line: 2, col: 19, rule: 'hex', text: '#fff' });
  });

  it('skips a line with a reason and counts it', () => {
    const res = checkText(
      'a.ts',
      "export const c = '#fff'; // color-check-ignore: partner brand asset\n",
    );
    expect(res.findings).toEqual([]);
    expect(res.ignoredLines).toBe(1);
  });

  it('skips with the marker in a CSS or HTML comment', () => {
    expect(
      checkText('a.css', '.a { color: red; } /* color-check-ignore: legacy print sheet */')
        .findings,
    ).toEqual([]);
    expect(
      checkText(
        'a.html',
        '<i fill="red"></i> <!-- color-check-ignore: embedded SVG from a vendor -->',
      ).findings,
    ).toEqual([]);
  });

  it('rejects the marker without a reason and still reports the finding', () => {
    const res = checkText('a.ts', "export const c = '#fff'; // color-check-ignore\n");
    expect(res.findings.map((f) => f.rule).sort()).toEqual(['hex', 'ignore-reason']);
    expect(res.ignoredLines).toBe(0);
    const blank = checkText('a.ts', "export const c = '#fff'; // color-check-ignore:   \n");
    expect(blank.findings.map((f) => f.rule).sort()).toEqual(['hex', 'ignore-reason']);
  });

  it('only skips the line that carries the marker', () => {
    const res = checkText(
      'a.ts',
      "const a = '#fff'; // color-check-ignore: reason\nconst b = '#eee';\n",
    );
    expect(res.findings).toHaveLength(1);
    expect(res.findings[0]?.line).toBe(2);
  });
});

describe('shouldScan', () => {
  it.each([
    ['apps/web/src/a.ts', true],
    ['apps/web/src/a.tsx', true],
    ['apps/web/index.html', true],
    ['packages/ui/src/base.css', true],
    ['packages/ui/src/a.js', true],
    ['packages/ui/src/a.mjs', true],
    ['packages/ui/src/a.cjs', true],
    ['packages/ui/src/a.jsx', true],
    ['docs/guide.mdx', true],
    ['packages/ui/src/tokens.css', false],
    // The desktop shell's copy of the palette it uses (plain pages, no bundler; ADR-0022).
    ['apps/desktop/shell-ui/tokens.css', false],
    ['apps/desktop/shell-ui/shell.css', true],
    // The setup screens are built there from apps/web, whose own setup folder is checked.
    ['apps/desktop/shell-ui/setup/assets/index.css', false],
    ['apps/desktop/src-tauri/target/debug/build/x/out/a.js', false],
    ['apps/web/src/shell/setup/look/setup.css', true],
    ['apps/web/src/a.test.ts', false],
    ['apps/web/src/a.test.tsx', false],
    ['packages/ui/scripts/fixtures/x.ts', false],
    ['apps/web/node_modules/x/index.js', false],
    ['apps/web/dist/index.html', false],
    ['packages/ui/storybook-static/index.html', false],
    ['apps/web/coverage/a.js', false],
    ['apps/web/reports/a.html', false],
    ['apps/web/playwright-report/index.html', false],
    ['apps/web/playwright-report-setup/index.html', false],
    ['apps/web/test-results/e2e-logs/trace.html', false],
    ['apps/web/README.md', false],
    ['apps/web/package.json', false],
  ])('%s -> %s', (path, expected) => {
    expect(shouldScan(path)).toBe(expected);
  });
});

describe('the command', () => {
  const dirs: string[] = [];
  afterAll(() => {
    for (const d of dirs) rmSync(d, { recursive: true, force: true });
  });

  const run = (root: string) =>
    spawnSync(process.execPath, [SCRIPT, '--root', root], { encoding: 'utf8' });

  it('exits 1 with file:line:col rule text lines for a tree with literals', () => {
    const res = run(join(FIXTURES, 'tree'));
    expect(res.status).toBe(1);
    const lines = res.stderr.split('\n').filter((l) => /^\S+:\d+:\d+ /.test(l));
    expect(lines).toContain('apps/web/src/bad.tsx:3:25 hex #fff');
    expect(lines.some((l) => /^apps\/web\/src\/bad\.tsx:3:\d+ colour-key /.test(l))).toBe(true);
    expect(lines.some((l) => /^apps\/web\/src\/bad\.tsx:5:\d+ colour-key /.test(l))).toBe(true);
  });

  it('skips tokens.css, test files, fixtures directories and the ignored lines; counts skips', () => {
    const res = run(join(FIXTURES, 'tree'));
    expect(res.stderr).not.toMatch(/^packages\/ui\/src\/tokens\.css:/m);
    expect(res.stderr).not.toContain('skipped.test.ts');
    expect(res.stderr).not.toContain('fixtures/skipped.ts');
    expect(res.stderr).not.toContain('ok.tsx');
    expect(res.stderr).toMatch(/ignored\.ts:2:\d+ ignore-reason/);
    expect(res.stderr).not.toMatch(/ignored\.ts:1:/);
    expect(res.stderr + res.stdout).toMatch(/1 line\(s\) skipped by color-check-ignore/);
  });

  it('skips node_modules, dist and similar directories', () => {
    const dir = mkdtempSync(join(tmpdir(), 'colors-'));
    dirs.push(dir);
    for (const rel of [
      'apps/web/node_modules/dep/index.js',
      'apps/web/dist/a.js',
      'packages/ui/storybook-static/a.js',
      'apps/web/coverage/a.js',
      'apps/web/reports/a.js',
    ]) {
      mkdirSync(dirname(join(dir, rel)), { recursive: true });
      writeFileSync(join(dir, rel), "export const c = '#123456';\n");
    }
    // One scanned, clean file: a tree where everything is skipped scans nothing and fails.
    mkdirSync(join(dir, 'apps/web/src'), { recursive: true });
    writeFileSync(join(dir, 'apps/web/src/ok.ts'), 'export const c = 1;\n');
    expect(run(dir).status).toBe(0);
  });

  it('exits 0 for a clean tree', () => {
    const res = run(join(FIXTURES, 'clean'));
    expect(res.status, res.stderr).toBe(0);
  });

  it('exits 0 on the real repository (apps/ and packages/)', () => {
    const res = spawnSync(process.execPath, [SCRIPT], {
      encoding: 'utf8',
      cwd: join(import.meta.dirname, '..'),
    });
    expect(res.status, res.stderr).toBe(0);
  });

  it('exits 1 when it scanned no files, and when the root is missing', () => {
    const dir = mkdtempSync(join(tmpdir(), 'colors-'));
    dirs.push(dir);
    mkdirSync(join(dir, 'apps'));
    const empty = run(dir);
    expect(empty.status).toBe(1);
    expect(empty.stderr).toMatch(/no files/i);
    const missing = run(join(dir, 'does-not-exist'));
    expect(missing.status).toBe(1);
  });

  it('works when the script and the tree live under a path with spaces', () => {
    const base = mkdtempSync(join(tmpdir(), 'colors \u00e9 '));
    dirs.push(base);
    const root = join(base, 'my repo');
    const scriptDir = join(root, 'packages', 'ui', 'scripts');
    mkdirSync(scriptDir, { recursive: true });
    cpSync(SCRIPT, join(scriptDir, 'check-colors.ts'));
    cpSync(join(FIXTURES, 'tree', 'apps'), join(root, 'apps'), { recursive: true });
    // No --root: the default is derived from the script's own location.
    const res = spawnSync(process.execPath, [join(scriptDir, 'check-colors.ts')], {
      encoding: 'utf8',
    });
    expect(res.status, res.stderr).toBe(1);
    expect(res.stderr).toContain('apps/web/src/bad.tsx:3:25 hex #fff');
  });
});
