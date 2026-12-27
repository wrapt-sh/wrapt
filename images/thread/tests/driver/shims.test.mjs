import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync, writeFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';

for (const agent of ['claude', 'codex']) {
  test(`${agent}: session lock blocks only matching resumes, passes all other argv unchanged`, t => {
    const dir = mkdtempSync('/tmp/wrapt-shim-');
    t.after(() => rmSync(dir, { recursive: true, force: true }));
    const sourcePath = new URL(`../../files/usr/local/lib/wrapt/shims/${agent}`, import.meta.url);
    const source = readFileSync(sourcePath, 'utf8');
    assert.match(source, /^#!\/bin\/sh\n/);
    assert.equal(statSync(sourcePath).mode & 0o777, 0o755);
    const real = join(dir, 'real');
    writeFileSync(real, '#!/bin/sh\nprintf "<%s>\\n" "$@"\n', { mode: 0o755 });
    const state = join(dir, 'driver.json');
    const wrapper = join(dir, agent);
    // Exercise the exact installed parser. Only relocate the two absolute image paths;
    // a script stand-in uses its interpreter explicitly on the sandboxed macOS host.
    writeFileSync(wrapper, source.replaceAll('/run/wrapt/threadd/driver.json', state)
      .replaceAll(`/usr/local/bin/${agent}`, `/bin/sh '${real}'`));
    const run = (value, args) => {
      if (value === null) rmSync(state, { force: true });
      else writeFileSync(state, typeof value === 'string' ? value : JSON.stringify(value));
      return spawnSync('/bin/sh', [wrapper, ...args], { encoding: 'utf8', timeout: 5000,
        env: { PATH: process.env.PATH }, cwd: dir });
    };
    const resume = agent === 'claude' ? ['--resume', 'fictional-session'] : ['resume', 'fictional-session'];
    const stateFor = driver => ({ driver, agent, session_id: 'fictional-session' });
    for (const driver of ['chat', 'console', 'switching']) {
      for (const args of [resume, ['--model', 'fictional-model', ...resume],
        agent === 'claude' ? ['--resume=fictional-session'] : resume,
        ...(agent === 'codex' ? [['resume', '--no-daemon', 'fictional-session'],
          ['resume', '-c', 'check_for_update_on_startup=false', 'fictional-session']] : [])]) {
        const result = run(stateFor(driver), args);
        assert.equal(result.status, 2, JSON.stringify(result));
        assert.equal(result.stdout, '');
        assert.match(result.stderr, /^.*session.*Wrapt.*\n$/);
        assert.equal(result.stderr.trim().split('\n').length, 1);
      }
    }
    const args = [...resume, '--model', 'two words', '', '*', '"quoted"', '$HOME'];
    const expected = args.map(a => `<${a}>\n`).join('');
    for (const stateValue of [null, {}, 'invalid-json', stateFor('none'),
      { ...stateFor('chat'), session_id: 'other-session' },
      { ...stateFor('chat'), agent: agent === 'claude' ? 'codex' : 'claude' }]) {
      const result = run(stateValue, args);
      assert.equal(result.status, 0, JSON.stringify(result));
      assert.equal(result.stdout, expected);
      assert.equal(result.stderr, '');
    }
    for (const args of [[], ['--version'], agent === 'claude' ? ['--resume'] : ['resume'], ['--', ...resume]]) {
      const result = run(stateFor('chat'), args);
      assert.equal(result.status, 0, JSON.stringify(result));
    }
  });
}

test('login shells put the root-owned shims directory first without losing PATH', () => {
  const sourcePath = new URL('../../files/etc/profile.d/wrapt-shims.sh', import.meta.url);
  const source = readFileSync(sourcePath, 'utf8');
  const result = spawnSync('/bin/sh', ['-c', `${source}\nprintf '%s' "$PATH"`], {
    env: { PATH: '/usr/bin:/bin' }, encoding: 'utf8', timeout: 5000,
  });
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, '/usr/local/lib/wrapt/shims:/usr/bin:/bin');
});

test('shims stay first when the later toolchain profile is sourced by a login shell', t => {
  const dir = mkdtempSync('/tmp/wrapt-shim-profile-');
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const toolchains = join(dir, 'wrapt-toolchains.sh');
  writeFileSync(toolchains, 'case ":$PATH:" in *":/opt/mise/shims:"*) ;; *) PATH="/opt/mise/shims:$PATH" ;; esac\nexport PATH\n');
  const source = readFileSync(new URL('../../files/etc/profile.d/wrapt-shims.sh', import.meta.url), 'utf8')
    .replaceAll('/etc/profile.d/wrapt-toolchains.sh', toolchains);
  const result = spawnSync('/bin/sh', ['-c', `${source}\n. '${toolchains}'\nprintf '%s' "$PATH"`], {
    env: { PATH: '/usr/bin:/bin' }, encoding: 'utf8', timeout: 5000,
  });
  assert.equal(result.status, 0, result.stderr);
  assert.equal(result.stdout, '/usr/local/lib/wrapt/shims:/opt/mise/shims:/usr/bin:/bin');
});
