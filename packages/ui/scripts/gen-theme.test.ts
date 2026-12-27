import { spawnSync } from 'node:child_process';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import { generateTheme } from './gen-theme.ts';

const PKG = join(import.meta.dirname, '..');
const SCRIPT = join(PKG, 'scripts', 'gen-theme.ts');

const FIXTURE = `
:root {
  --bg: #ffffff;
  --chrome: #f3f3f2;
  --rail-on: #e3e3e1;
  --fg-3: #6e717a;
  --st-done: #5e6ad2;
  --s1: #2a78d6;
  --ansi-bright-red: #ff9b9b;
  --r-xs: 4px;
  --r-sm: 6px;
  --r: 8px;
  --r-lg: 12px;
  --shadow: 0 0 1px #000;
  --shadow-sm: 0 1px 2px #000;
  --btn-shadow: 0 1px 2px #000;
  --font: 'Inter Variable', sans-serif;
  --mono: 'JetBrains Mono Variable', monospace;
  --fs-sm: 12px;
  --fs-2xs: 11px;
  --control-h: 28px;
  --control-h-sm: 24px;
  --row-h: 40px;
  --bar-h: 46px;
  --ease: ease-out;
  --dur-fast: 150ms;
  --dur: 200ms;
  --ls-eyebrow: 0.06em;
  --ls-body: -0.003em;
  --z-toast: 60;
  --av-l: 0.62;
  --lh: 1.5;
  --ring-focus: 0 0 0 3px #000;
}
`;

const withTokens = (extra: string): string => FIXTURE.replace('}\n', `${extra}\n}\n`);

describe('generateTheme', () => {
  const out = generateTheme(FIXTURE);

  it('starts with a "generated, do not edit" header and one @theme inline block', () => {
    expect(out.startsWith('/*')).toBe(true);
    expect(out).toMatch(/generated/i);
    expect(out).toMatch(/do not edit/i);
    expect(out.match(/@theme inline \{/g)).toHaveLength(1);
  });

  it('resets the mapped Tailwind namespaces before the mappings', () => {
    for (const ns of ['color', 'radius', 'shadow', 'font', 'text', 'tracking']) {
      const reset = `--${ns}-*: initial;`;
      expect(out).toContain(reset);
      expect(out.indexOf(reset)).toBeLessThan(out.indexOf('--color-bg:'));
    }
  });

  it('maps colours by their own name', () => {
    expect(out).toContain('--color-bg: var(--bg);');
    expect(out).toContain('--color-fg-3: var(--fg-3);');
    expect(out).toContain('--color-chrome: var(--chrome);');
    expect(out).toContain('--color-rail-on: var(--rail-on);');
    expect(out).toContain('--color-st-done: var(--st-done);');
    expect(out).toContain('--color-s1: var(--s1);');
    expect(out).toContain('--color-ansi-bright-red: var(--ansi-bright-red);');
  });

  it("maps agent logo colours with a part suffix (Codex's gradient stops and plate, TC1)", () => {
    const agents = generateTheme(
      withTokens(
        '  --agent-claude: #000000;\n  --agent-codex-1: #000000;\n  --agent-codex-plate: #ffffff;',
      ),
    );
    expect(agents).toContain('--color-agent-claude: var(--agent-claude);');
    expect(agents).toContain('--color-agent-codex-1: var(--agent-codex-1);');
    expect(agents).toContain('--color-agent-codex-plate: var(--agent-codex-plate);');
  });

  it('maps radius, shadow, font, text, spacing, ease and tracking', () => {
    expect(out).toContain('--radius-xs: var(--r-xs);');
    expect(out).toContain('--radius-sm: var(--r-sm);');
    expect(out).toContain('--radius-md: var(--r);');
    expect(out).toContain('--radius-lg: var(--r-lg);');
    // --shadow-sm is mapped through an alias: Tailwind emits a used theme variable into :root, and
    // `--shadow-sm: var(--shadow-sm)` would be a self-reference.
    expect(out).toContain('--shadow-sm: var(--ref-shadow-sm);');
    expect(out).toContain(':root {\n  --ref-shadow-sm: var(--shadow-sm);\n}');
    expect(out).not.toContain('--shadow-sm: var(--shadow-sm);');
    expect(out).toContain('--shadow-md: var(--shadow);');
    expect(out).toContain('--shadow-btn: var(--btn-shadow);');
    expect(out).toContain('--font-sans: var(--font);');
    expect(out).toContain('--font-mono: var(--mono);');
    expect(out).toContain('--text-sm: var(--fs-sm);');
    expect(out).toContain('--text-2xs: var(--fs-2xs);');
    expect(out).toContain('--spacing-control: var(--control-h);');
    expect(out).toContain('--spacing-control-sm: var(--control-h-sm);');
    expect(out).toContain('--spacing-row: var(--row-h);');
    expect(out).toContain('--spacing-bar: var(--bar-h);');
    expect(out).toContain('--ease-standard: var(--ease);');
    expect(out).toContain('--default-transition-duration: var(--dur-fast);');
    expect(out).toContain('--default-transition-timing-function: var(--ease);');
    expect(out).toContain('--tracking-eyebrow: var(--ls-eyebrow);');
    expect(out).toContain('--tracking-body: var(--ls-body);');
  });

  it('does not map layers, --dur, avatars, --lh or --ring-focus', () => {
    for (const unmapped of ['--z-toast', '--av-l', '--lh', '--ring-focus']) {
      expect(out).not.toContain(`: var(${unmapped});`);
    }
    expect(out).not.toContain('var(--dur);');
  });

  it('is deterministic', () => {
    expect(generateTheme(FIXTURE)).toBe(out);
  });

  it('fails on a token no rule classifies, naming it', () => {
    expect(() => generateTheme(withTokens('--mystery: 1px;'))).toThrow(/--mystery/);
  });

  it('fails on a Tailwind namespace name other than --shadow-sm', () => {
    expect(() => generateTheme(withTokens('--color-brand: #000;'))).toThrow(/--color-brand/);
    expect(() => generateTheme(withTokens('--radius-md: 3px;'))).toThrow(/--radius-md/);
    expect(() => generateTheme(withTokens('--font-sans: x;'))).toThrow(/--font-sans/);
  });
});

describe('gen-theme --check', () => {
  const dirs: string[] = [];
  afterEach(() => {
    for (const d of dirs.splice(0)) rmSync(d, { recursive: true, force: true });
  });

  function run(root: string, ...args: string[]) {
    return spawnSync(process.execPath, [SCRIPT, '--root', root, ...args], { encoding: 'utf8' });
  }

  function tempPackage(): string {
    const dir = mkdtempSync(join(tmpdir(), 'gen-theme-'));
    dirs.push(dir);
    mkdirSync(join(dir, 'src'));
    cpSync(join(PKG, 'src', 'tokens.css'), join(dir, 'src', 'tokens.css'));
    return dir;
  }

  it('exits 0 on the real tree', () => {
    const res = spawnSync(process.execPath, [SCRIPT, '--check'], { encoding: 'utf8', cwd: PKG });
    expect(res.status, res.stderr).toBe(0);
  });

  it('writes the file by default and then passes --check', () => {
    const dir = tempPackage();
    const gen = run(dir);
    expect(gen.status, gen.stderr).toBe(0);
    const text = readFileSync(join(dir, 'src', 'theme.gen.css'), 'utf8');
    expect(text).toBe(generateTheme(readFileSync(join(dir, 'src', 'tokens.css'), 'utf8')));
    expect(run(dir, '--check').status).toBe(0);
  });

  it('exits 1 with a diff when the output is stale', () => {
    const dir = tempPackage();
    run(dir);
    const file = join(dir, 'src', 'theme.gen.css');
    writeFileSync(
      file,
      readFileSync(file, 'utf8').replace('--color-bg: var(--bg);', '--color-bg: red;'),
    );
    const res = run(dir, '--check');
    expect(res.status).toBe(1);
    expect(res.stderr).toMatch(/theme\.gen\.css/);
    expect(res.stderr).toContain('--color-bg');
  });

  it('exits 1 when the output is missing', () => {
    const dir = tempPackage();
    const res = run(dir, '--check');
    expect(res.status).toBe(1);
    expect(res.stderr).toMatch(/missing/i);
  });
});

describe('gen-theme run from a path with spaces and non-ASCII characters', () => {
  it('still runs main() (the entry-point guard must not compare percent-encoded paths)', () => {
    const base = mkdtempSync(join(tmpdir(), 'gen theme \u00e9 '));
    try {
      const pkg = join(base, 'my pkg');
      mkdirSync(join(pkg, 'scripts'), { recursive: true });
      mkdirSync(join(pkg, 'src', 'tokens'), { recursive: true });
      cpSync(SCRIPT, join(pkg, 'scripts', 'gen-theme.ts'));
      cpSync(join(PKG, 'src', 'tokens', 'parse.ts'), join(pkg, 'src', 'tokens', 'parse.ts'));
      cpSync(join(PKG, 'src', 'tokens.css'), join(pkg, 'src', 'tokens.css'));
      const res = spawnSync(process.execPath, [join(pkg, 'scripts', 'gen-theme.ts')], {
        encoding: 'utf8',
      });
      expect(res.status, res.stderr).toBe(0);
      expect(readFileSync(join(pkg, 'src', 'theme.gen.css'), 'utf8')).toContain('--color-bg');
    } finally {
      rmSync(base, { recursive: true, force: true });
    }
  });
});
