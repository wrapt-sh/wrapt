import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

/*
 * A baseline no test takes is never compared again, so the screen it shows loses its check without
 * a failing run (an edit of the phone spec dropped eight of its tests). The phone
 * spec names each shot literally (`shot(page, 'inbox')` → `inbox-<theme>.png`), so every baseline
 * in its folder must be named by it.
 */
const visual = join(import.meta.dirname, '..', 'visual');

function unnamedBaselines(spec: string): string[] {
  const text = readFileSync(join(visual, spec), 'utf8');
  return readdirSync(join(visual, '__baselines__', spec))
    .map((file) => file.replace(/-(light|dark)\.png$/, ''))
    .filter((name, index, all) => all.indexOf(name) === index)
    .filter((name) => !text.includes(`'${name}'`));
}

describe('visual baselines', () => {
  it('every phone baseline is taken by a test of mobile.visual.ts', () => {
    expect(unnamedBaselines('mobile.visual.ts')).toEqual([]);
  });
});
