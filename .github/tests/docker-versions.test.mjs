// Docker on a computer that runs agents, or Wrapt itself, has the version that the thread image has. Every script that
// installs it is a file of its own, so each names the version; images/thread/versions.toml decides.
// Node built-ins only. Run: node --test .github/tests/docker-versions.test.mjs
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';

const root = join(import.meta.dirname, '../..');
const read = (path) => readFileSync(join(root, path), 'utf8');

const section = read('images/thread/versions.toml').split('[docker]\n')[1].split('\n[')[0];
const docker = Object.fromEntries([...section.matchAll(/^(\w+) = "(.*)"$/gm)].map((m) => [m[1], m[2]]));
const ENGINE = `5:${docker.engine}-${docker.release}`;
const CONTAINERD = `${docker.containerd}-${docker.containerd_release}`;
const BUILDX = `${docker.buildx}-${docker.release}`;

const PLACES = {
  'crates/apps/cli/assets/provision.sh': [ENGINE, CONTAINERD, BUILDX],
  'crates/modules/threads/impl/assets/runner/wrapt-install.sh': [ENGINE, CONTAINERD, BUILDX],
  'crates/sandbox/lima/assets/harness-threads.yaml': [ENGINE, CONTAINERD, BUILDX],
  // It leaves the builder to apt: nothing is built on a server.
  'crates/services/relocation/impl/assets/server/install-server.sh': [ENGINE, CONTAINERD],
  'dev/threads-remote/provision.sh': [ENGINE, CONTAINERD, BUILDX],
  'dev/threads-vm/harness-threads.yaml': [ENGINE, CONTAINERD, BUILDX],
  'dev/threads-vm/provision-docker.sh': [ENGINE, CONTAINERD, BUILDX],
};

test('every script installs the Docker of the thread image', () => {
  for (const [path, want] of Object.entries(PLACES)) {
    // Some scripts keep the part after `~` in DOCKER_V_SUFFIX.
    const text = read(path);
    const suffix = /^DOCKER_V_SUFFIX='(.*)'$/m.exec(text)?.[1];
    const named = [...text.replaceAll('$DOCKER_V_SUFFIX', suffix).matchAll(/(?:\d+:)?\d+\.\d+\.\d+-\d+~ubuntu[\w.~]+/g)].map((m) => m[0]);
    assert.deepEqual([...new Set(named)].sort(), [...want].sort(), path);
  }
});

test('no other file names a version of its own', () => {
  const found = execFileSync('git', ['grep', '-lE', String.raw`[0-9]+\.[0-9]+\.[0-9]+-[0-9]+~(ubuntu|\$DOCKER_V_SUFFIX)`], { cwd: root, encoding: 'utf8' })
    .split('\n')
    .filter((p) => p && !/^(images\/thread|dev\/licences|docs\/changelog)\/|(^|\/)test[-.]|\.test\.mjs$/.test(p));
  assert.deepEqual(found, Object.keys(PLACES).sort());
});

test('a newer Docker is never replaced by an older one', () => {
  for (const path of Object.keys(PLACES)) assert.doesNotMatch(read(path), /--allow-downgrades/, path);
});

test('the guide names the Docker that the command installs', () => {
  const [, guide] = /It installs Docker (\d+\.\d+) /.exec(read('docs/self-hosting.md')) ?? [];
  assert.equal(guide, docker.engine.split('.').slice(0, 2).join('.'));
});
