import { describe, expect, it } from 'vitest';
import { classesOf, markModule, markUtilities, strayRules } from './mark.ts';

describe('markUtilities', () => {
  const marked = (rules: string) =>
    markUtilities(`@layer utilities {${rules}}`, 'wp-x').replace(/\s+/g, ' ');

  it.each([
    ['.p-4 { padding: 1rem }', '.p-4:where(.wp-x) {'],
    ['.sm\\:p-2 { padding: 1px }', '.sm\\:p-2:where(.wp-x) {'],
    ['.w-\\[calc\\(1px\\+2px\\)\\] { width: 3px }', '.w-\\[calc\\(1px\\+2px\\)\\]:where(.wp-x) {'],
    ['.hover\\:a:hover { top: 0 }', '.hover\\:a:where(.wp-x):hover {'],
    [
      ':where(.space-y-1 > :not(:last-child)) { top: 0 }',
      ':where(.space-y-1:where(.wp-x) > :not(:last-child)) {',
    ],
    ['@media (width > 1px) { .p-4 { top: 0 } }', '{ .p-4:where(.wp-x) {'],
  ])('%s', (rule, expected) => {
    expect(marked(rule)).toContain(expected);
  });

  it('leaves what is nested in a marked rule, and other layers', () => {
    expect(marked('.a { &:hover { .b & { top: 0 } } }').match(/wp-x/g)).toHaveLength(1);
    expect(markUtilities('@layer theme { :root { --a: 1 } }', 'wp-x')).not.toContain('wp-x');
  });
});

describe('the mark on a class list', () => {
  it('is added unless the list has it as a whole name', async () => {
    const code = encodeURIComponent(markModule('wp-counters'));
    const { mark } = (await import(`data:text/javascript,${code}`)) as {
      mark: (props: object) => { className: string };
    };
    const marked = (className: string) => mark({ className }).className;
    expect(marked('p-4')).toBe('p-4 wp-counters');
    expect(marked('wp-counters-tile w-[333px]')).toBe('wp-counters-tile w-[333px] wp-counters');
    expect(marked('my-wp-counters')).toBe('my-wp-counters wp-counters');
    for (const list of ['wp-counters', 'p-4 wp-counters', 'wp-counters\n  p-4', '']) {
      expect(marked(list)).toBe(list);
    }
  });
});

describe('the own rules of a plugin', () => {
  it('must start with a class or an id that is only the plugin’s', () => {
    const css = `
      .counters-tile { top: 0 }
      #counters { top: 0 }
      .counters-tile > .hidden { top: 0 }
      @keyframes spin { from { top: 0 } to { top: 1px } }
      button { top: 0 }
      .counters-tile, body { top: 0 }
      @media print { .hidden .counters-tile { top: 0 } }
      :root { --line: red }`;
    expect(strayRules(css, 'a.css', (name) => name === 'hidden')).toEqual([
      'a.css:6: "button"',
      'a.css:7: "body"',
      'a.css:8: ".hidden .counters-tile"',
      'a.css:9: ":root"',
    ]);
    expect(classesOf(css)).toEqual(['counters-tile', 'hidden']);
  });
});
