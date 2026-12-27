import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

/* CSS-only phone fixes (OS3e): class and rule checks, since jsdom has no layout. */
const read = (path: string) => readFileSync(new URL(`../../../${path}`, import.meta.url), 'utf8');

describe('44 px hit targets and 16 px inputs on phones', () => {
  it('Button grows to 44 px under md in every size', () => {
    const source = read('packages/ui/src/components/button.tsx');
    expect(source).toContain('px-2.5 max-md:h-11');
    expect(source).toContain('text-sm max-md:h-11');
    expect(source).toContain("icon: 'size-control rounded-[7px] px-0 max-md:size-11'");
    expect(source).toContain("'icon-sm': 'size-control-sm rounded-sm px-0 max-md:size-11'");
  });

  it('Input and Textarea use 16 px text under md (no iOS zoom on focus)', () => {
    expect(read('packages/ui/src/components/input.tsx')).toContain(
      'max-md:h-11 max-md:text-[16px]',
    );
    expect(read('packages/ui/src/components/textarea.tsx')).toContain('max-md:text-[16px]');
  });

  it('the editor toolbar scrolls sideways with 44 px buttons at phone width', () => {
    const css = read('packages/editor/src/editor.css');
    const block = css.slice(css.indexOf('@media (max-width: 767px)'));
    expect(block).toMatch(/\.wrapt-toolbar\s*{[^}]*overflow-x:\s*auto/);
    expect(block).toMatch(/\.wrapt-toolbar button\s*{[^}]*min-height:\s*44px/);
  });
});

describe('scrolling containers on phones', () => {
  it('Panel bodies scroll sideways and give tables a minimum width under md', () => {
    const source = read('apps/web/src/shell/parts/Panel.tsx');
    expect(source).toContain('max-md:overflow-x-auto');
    expect(source).toContain('max-md:[&_table]:min-w-[560px]');
  });

  it('the Notes tree is one compact horizontal strip above the page (mockup phone layout)', () => {
    const source = read('apps/web/src/modules/notes/components/NotesLayout.tsx');
    expect(source).toContain('grid-cols-1');
    expect(source).toContain('max-md:flex-row');
    expect(source).not.toContain('max-md:max-h-[40dvh]');
    expect(read('apps/web/src/modules/notes/components/Tree.tsx')).toContain('overflow-x-auto');
  });

  it('the Tasks and CRM boards snap one column at a time', () => {
    const tasks = read('apps/web/src/modules/tasks/components/TaskBoard.tsx');
    const crm = read('apps/web/src/modules/crm/components/Board.tsx');
    for (const source of [tasks, crm]) {
      expect(source).toContain('max-md:snap-x');
      expect(source).toContain('max-md:snap-mandatory');
      expect(source).toContain('max-md:snap-center');
      expect(source).toContain('touchMenuTrigger={phone}');
    }
  });

  it('the Tasks type filters scroll sideways in one row', () => {
    const source = read('apps/web/src/modules/tasks/components/TasksScreen.tsx');
    expect(source).toContain('max-md:flex-nowrap max-md:overflow-x-auto');
  });
});
