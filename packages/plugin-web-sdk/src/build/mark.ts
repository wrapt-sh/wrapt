/**
 * Keeps the styles of a plugin on the plugin's own elements.
 *
 * A plugin's sheet is loaded next to the app's, and both have rules for the same utility classes.
 * With `p-4 sm:p-2` on an element of the app, a second `.p-4` in a sheet that comes later would win
 * over the app's `sm:p-2`. So every class list that the plugin writes gets one more class, the mark
 * of the plugin (`wp-<id>`), and every utility rule of its sheet applies only where the mark is.
 * `:where()` keeps the weight of a rule as it was.
 */
import postcss, { type AtRule, type Rule } from 'postcss';

export const markOf = (plugin: string): string => `wp-${plugin}`;

const CLASS = /\.(?:\\.|[^\s.:>+~[\](),\\])+/s;

/** Whether a rule is inside another one, where `&` already stands for the marked selector. */
function isNested(rule: Rule): boolean {
  for (let up = rule.parent; up; up = up.parent as Rule['parent']) {
    if (up.type === 'rule') return true;
  }
  return false;
}

/** Adds the mark to the rules in `@layer utilities` of a sheet that Tailwind wrote (not minified). */
export function markUtilities(css: string, mark: string): string {
  const sheet = postcss.parse(css);
  sheet.walkAtRules('layer', (layer: AtRule) => {
    if (layer.params !== 'utilities') return;
    layer.walkRules((rule) => {
      if (isNested(rule)) return;
      // The first class of an outer selector is the utility, whatever follows it: `.p-4`,
      // `.group-hover\:flex:is(…)` or `:where(.space-y-1 > :not(:last-child))`.
      const marked = rule.selector.replace(CLASS, `$&:where(.${mark})`);
      if (marked === rule.selector) throw new Error(`Not a utility rule: ${rule.selector}`);
      rule.selector = marked;
    });
  });
  return sheet.toString();
}

/** The name of the class that a selector starts with, as it is in the class list. */
const firstClass = (selector: string): string | undefined =>
  CLASS.exec(selector)?.[0].slice(1).replace(/\\(.)/gs, '$1');

/** The classes that the selectors of a style file start with. */
export function classesOf(css: string): string[] {
  const names = new Set<string>();
  postcss.parse(css).walkRules((rule) => {
    for (const name of rule.selectors.map(firstClass)) if (name !== undefined) names.add(name);
  });
  return [...names];
}

/**
 * The rules of a plugin's own style files that would reach elements of the app; one line each. Such
 * a rule has no class or id, or starts with a class that means something in Wrapt (`isTaken`).
 */
export function strayRules(
  css: string,
  file: string,
  isTaken: (name: string) => boolean = () => false,
): string[] {
  const found: string[] = [];
  postcss.parse(css, { from: file }).walkRules((rule: Rule) => {
    const parent = rule.parent;
    if (isNested(rule)) return;
    if (parent?.type === 'atrule' && /keyframes$/.test((parent as AtRule).name)) return;
    for (const selector of rule.selectors) {
      const name = firstClass(selector);
      if (name === undefined ? /#[\w-]/.test(selector) : !isTaken(name)) continue;
      found.push(`${file}:${String(rule.source?.start?.line ?? 1)}: "${selector}"`);
    }
  });
  return found;
}

const MARK_PROPS = `
const cache = new WeakMap();
const add = (value) => {
  if (typeof value === 'string') {
    return value === '' || value.split(/\\s+/).includes(MARK) ? value : value + ' ' + MARK;
  }
  if (typeof value !== 'function') return value;
  let marked = cache.get(value);
  if (!marked) cache.set(value, (marked = (...args) => add(value(...args))));
  return marked;
};
export const mark = (props) => {
  let out = props;
  for (const key in props) {
    if (key !== 'className' && !key.endsWith('ClassName')) continue;
    const value = add(props[key]);
    if (value === props[key]) continue;
    if (out === props) out = { ...props };
    out[key] = value;
  }
  return out;
};
`;

export const markModule = (mark: string): string =>
  `const MARK = ${JSON.stringify(mark)};${MARK_PROPS}`;

/** The JSX runtime that a plugin's files are compiled for: React's, with the mark on class lists. */
export const jsxModule = (markId: string): string => `
import { Fragment, jsx as one, jsxs as many } from 'react/jsx-runtime';
import { mark } from ${JSON.stringify(markId)};
export { Fragment };
export const jsx = (type, props, key) => one(type, mark(props), key);
export const jsxs = (type, props, key) => many(type, mark(props), key);
`;

/** `react` as a plugin's files import it: \`createElement\` and \`cloneElement\` add the mark too. */
export const reactModule = (markId: string, names: readonly string[]): string => `
import { cloneElement as clone, createElement as create } from 'react';
import { mark } from ${JSON.stringify(markId)};
export { ${names.filter((name) => name !== 'createElement' && name !== 'cloneElement').join(', ')} } from 'react';
export const createElement = (type, props, ...children) => create(type, mark(props), ...children);
export const cloneElement = (element, props, ...children) => clone(element, mark(props), ...children);
`;
