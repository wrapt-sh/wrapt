import axe from 'axe-core';

/**
 * Runs axe over `container` and returns every violation.
 * `color-contrast` is off: jsdom has no layout; the story projects run it in real Chromium.
 */
export async function runAxe(container: Element) {
  const results = await axe.run(container, { rules: { 'color-contrast': { enabled: false } } });
  return results.violations.map((v) => ({
    id: v.id,
    impact: v.impact,
    help: v.help,
    nodes: v.nodes.map((n) => n.html),
  }));
}
