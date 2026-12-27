import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

const dir = join(import.meta.dirname, '..', 'src', 'shell', 'frame');
const read = (file: string): string => readFileSync(join(dir, file), 'utf8');

// Base UI's Menu pulls Floating UI (~57 KB gzip) into whatever imports it. The account menu must
// load it on intent, so the frame (in the entry chunk) may only import the trigger's Button.
// The build-based check (budgets.json `mustBeLazy`, plan 4.11) arrives with the budgets group.
describe('account menu keeps Base UI Menu out of the entry chunk', () => {
  it('AccountMenu.tsx imports no Menu part statically and lazy-loads the popup', () => {
    const source = read('AccountMenu.tsx');
    const imports = [...source.matchAll(/import\s*\{([^}]*)\}\s*from\s*'@wrapt\/ui'/g)].flatMap(
      (m) => (m[1] ?? '').split(',').map((name) => name.trim()),
    );
    expect(imports.filter((name) => /^Menu/.test(name))).toEqual([]);
    expect(source).toMatch(/import\('\.\/AccountMenuPopup'\)/);
    expect(source).toMatch(/createRetryableLazy\(/);
  });

  it('no other eager frame file imports a Menu part from @wrapt/ui', () => {
    for (const file of [
      'AppFrame.tsx',
      'ModuleRail.tsx',
      'RailItem.tsx',
      'ViewBar.tsx',
      'ButtonLink.tsx',
    ]) {
      expect(read(file)).not.toMatch(/\bMenu[A-Za-z]*\b[^;]*from\s*'@wrapt\/ui'/);
    }
  });

  it('AccountMenuPopup.tsx holds the menu', () => {
    expect(read('AccountMenuPopup.tsx')).toMatch(/MenuContent/);
  });

  it('the old theme menu files are gone', () => {
    for (const file of ['ThemeMenu.tsx', 'ThemeMenuPopup.tsx']) {
      expect(() => read(file)).toThrow();
    }
  });
});
