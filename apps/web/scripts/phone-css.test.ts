import { readFileSync } from 'node:fs';
import { describe, expect, it } from 'vitest';

const css = readFileSync(
  new URL('../../../packages/media/src/player/player.css', import.meta.url),
  'utf8',
);

describe('the media player at phone width (OS3e)', () => {
  it('narrows at the phone breakpoint (767 px) and lets the control row wrap', () => {
    expect(css).toContain('@media (max-width: 767px)');
    expect(css).not.toContain('max-width: 860px');
    const block = css.slice(css.indexOf('@media (max-width: 767px)'));
    expect(block).toMatch(/\.wrapt-player-row\s*{[^}]*flex-wrap:\s*wrap/);
  });
});
