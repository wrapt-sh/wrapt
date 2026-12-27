import axe from 'axe-core';

/**
 * Runs axe over `container` and returns critical and serious violations only.
 * `color-contrast` is off: jsdom has no layout; contrast is covered in the design-system slice.
 */
export async function runAxe(container: Element) {
  const results = await axe.run(container, { rules: { 'color-contrast': { enabled: false } } });
  return results.violations
    .filter((v) => v.impact === 'critical' || v.impact === 'serious')
    .map((v) => ({ id: v.id, impact: v.impact, help: v.help, nodes: v.nodes.map((n) => n.html) }));
}
