import { describe, expect, it } from 'vitest';
import { localRunnerReasons } from './local-runner-copy';

describe('localRunnerReasons', () => {
  it('says why in plain words, without naming internal programs', () => {
    const said = localRunnerReasons([
      { code: 'tools_missing', message: 'Missing tools: wrapt-threadd.' },
      { code: 'toolchain_missing', message: 'No verified toolchain bundle: none.' },
    ]);
    expect(said).toEqual([
      'Some programs threads need are not installed on this computer.',
      'The tools threads need on this computer are not installed yet.',
    ]);
    expect(said.join(' ')).not.toContain('wrapt-threadd');
  });

  it('falls back to the server sentence for a code without copy', () => {
    expect(localRunnerReasons([{ code: 'something_new', message: 'Something new.' }])).toEqual([
      'Something new.',
    ]);
  });
});
