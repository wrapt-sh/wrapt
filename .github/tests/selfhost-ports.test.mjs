// The self-host check starts a Caddy on ports 80 and 443. Some of GitHub's machines have a program
// of their own on 127.0.0.2:443, so Docker must not publish the ports on every address there.
// Node built-ins only. Run: node --test .github/tests/selfhost-ports.test.mjs
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const action = readFileSync('.github/actions/docker-as-installed/action.yml', 'utf8');

test('the ports of the stack are published on 127.0.0.1 only', () => {
  // The jq filter that the job applies to the machine's daemon.json, run on two examples.
  const filter = action.match(/sudo jq '([^']+)' \\\n\s+\/etc\/docker\/daemon\.json/)?.[1];
  assert.ok(filter, 'the action edits daemon.json with jq');
  const jobs = readFileSync('.github/workflows/selfhost-boot.yml', 'utf8');
  assert.equal(jobs.match(/uses: \.\/\.github\/actions\/docker-as-installed$/gm)?.length, 2, 'both jobs that start a stack use it');
  for (const before of [{}, { features: { cdi: true }, 'default-network-opts': { overlay: { a: 'b' } } }]) {
    const r = spawnSync('jq', ['-c', filter], { input: JSON.stringify(before), encoding: 'utf8' });
    assert.equal(r.status, 0, r.stderr);
    const after = JSON.parse(r.stdout);
    assert.equal(after['default-network-opts']?.bridge?.['com.docker.network.bridge.host_binding_ipv4'], '127.0.0.1');
    assert.equal(after.features['containerd-snapshotter'], true);
    assert.deepEqual({ ...before.features, 'containerd-snapshotter': true }, after.features, 'keeps the other features');
    assert.deepEqual(after['default-network-opts'].overlay, before['default-network-opts']?.overlay, 'keeps the other drivers');
  }
});
