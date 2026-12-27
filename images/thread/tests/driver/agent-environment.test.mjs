// Offline regressions for start-document validation (the login-shell credential export is gone, F2-2). Fictional data only.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readdirSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
// Keep the wrapt regressions in the existing CI entry point without changing the workflow.
import './contract-harness.test.mjs';

const here = dirname(fileURLToPath(import.meta.url));
const apply = fileURLToPath(new URL('../../files/usr/local/sbin/wrapt-apply-environment', import.meta.url));
const invalid = fileURLToPath(new URL('../fixtures/environment-invalid/', import.meta.url));

for (const fixture of readdirSync(invalid).filter(name => name.endsWith('.json')).sort()) {
  test(`start document rejects ${fixture} with status 2 before runtime configuration`, () => {
    // Guard the first post-validation operation: even a regression must never write host /etc files.
    const result = spawnSync('/bin/bash', ['--noprofile', '--norc', '-c', `
      getent() { printf '%s\\n' 'unexpected runtime configuration after validation' >&2; return 99; }
      export -f getent
      exec /bin/bash --noprofile --norc "$@"
    `, '_', apply, join(invalid, fixture)], {
      env: { PATH: process.env.PATH, HOME: here, BASH_ENV: '/dev/null' }, encoding: 'utf8', timeout: 5000,
    });
    const evidence = JSON.stringify({ fixture, ...result }, null, 2);
    assert.equal(result.status, 2, evidence);
    assert.match(result.stderr, /invalid document, nothing was written|the document is not valid JSON/, evidence);
    if (fixture === 'acme-url-in-document.json') {
      assert.match(result.stderr, /unknown field endpoints\./, evidence);
    }
  });
}
