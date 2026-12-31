import { describe, expect, it } from 'vitest';
import { classesOf, markUtilities, strayRules } from './mark.ts';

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
