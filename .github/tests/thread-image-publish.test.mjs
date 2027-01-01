// images/thread/publish.sh is the only step of thread-image.yml that writes to a registry. Here skopeo and docker are
// stand-ins that write down how they were called.
import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { test } from "node:test";

const script = resolve("images/thread/publish.sh");
const sha = (text) => `sha256:${createHash("sha256").update(text).digest("hex")}`;
const IMAGE = "registry.example/wrapt-thread";

/** An archive as `docker buildx build --output type=docker,dest=` writes it, without the layers. */
function archive(dir, name, architecture) {
  const root = join(dir, `${name}.d`);
  const config = JSON.stringify({ architecture, os: "linux" });
  const manifest = JSON.stringify({ config: { digest: sha(config) }, layers: [] });
  mkdirSync(join(root, "blobs/sha256"), { recursive: true });
  for (const blob of [config, manifest]) {
    writeFileSync(join(root, "blobs/sha256", sha(blob).slice(7)), blob);
  }
  writeFileSync(join(root, "index.json"), JSON.stringify({ manifests: [{ digest: sha(manifest) }] }));
  execFileSync("tar", ["-cf", join(dir, `${name}.tar`), "-C", root, "blobs", "index.json"]);
  return { config: sha(config), manifest: sha(manifest) };
}

function publish(t, { inspect = 'echo "manifest unknown" >&2; exit 1', change = () => {}, copy = "" } = {}) {
  const dir = mkdtempSync(join(tmpdir(), "publish-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const work = join(dir, "work");
  const bin = join(dir, "bin");
  mkdirSync(work);
  mkdirSync(bin);
  const images = {};
  for (const arch of ["amd64", "arm64"]) {
    images[arch] = archive(work, `image-${arch}`, arch);
    writeFileSync(join(work, `image-${arch}.id`), `${images[arch].config}\n`);
  }
  archive(work, "image-source", "amd64");
  change(work, images);
  const log = join(dir, "log");
  writeFileSync(log, "");
  const says = `echo "$(basename "$0") $*" >>"${log}"\n`;
  writeFileSync(join(bin, "skopeo"), `#!/bin/sh\n${says}case "$1" in inspect) ${inspect} ;; copy) ${copy || ":"} ;; esac\n`, { mode: 0o755 });
  writeFileSync(join(bin, "docker"), `#!/bin/sh\n${says}case "$*" in *inspect*) echo sha256:list ;; esac\n`, { mode: 0o755 });
  const r = spawnSync("bash", [script, work, IMAGE, "2027.01.01.1"], {
    encoding: "utf8",
    env: { PATH: `${bin}:${process.env.PATH}`, HOME: dir },
  });
  const calls = readFileSync(log, "utf8").split("\n").filter(Boolean).map((l) => l.replaceAll(`${work}/`, ""));
  const wrote = calls.filter((l) => /^skopeo copy|imagetools create/.test(l));
  return { ...r, images, wrote };
}

test("the source comes first, then both images by digest, and the version last", (t) => {
  const { status, stderr, stdout, images, wrote } = publish(t);
  assert.equal(status, 0, stderr);
  assert.deepEqual(
    wrote.map((l) => l.replace(/ --(?:all|preserve-digests|retry-times \d+)/g, "")),
    [
      `skopeo copy oci-archive:image-source.tar docker://${IMAGE}:2027.01.01.1-source`,
      `skopeo copy oci-archive:image-amd64.tar docker://${IMAGE}@${images.amd64.manifest}`,
      `skopeo copy oci-archive:image-arm64.tar docker://${IMAGE}@${images.arm64.manifest}`,
      `docker buildx imagetools create -t ${IMAGE}:2027.01.01.1 ${IMAGE}@${images.amd64.manifest} ${IMAGE}@${images.arm64.manifest}`,
    ],
  );
  // Each line with its section: the two keys have the same name, and nothing reads one that is at the end of the file.
  const line = 'thread_image = "registry.example/wrapt-thread:2027.01.01.1@sha256:list"';
  assert.deepEqual(stdout.match(/^\[.*\]\n.*$/gm), [`[threads.pairing]\n${line}`, `[runners.lima]\n${line}`]);
});

test("Docker's newer image store names an image by its manifest: the same image", (t) => {
  const { status, stderr } = publish(t, {
    change: (work, images) => writeFileSync(join(work, "image-arm64.id"), images.arm64.manifest),
  });
  assert.equal(status, 0, stderr);
});

test("nothing is pushed when an archive is not the image that was tested", (t) => {
  const { status, stderr, wrote } = publish(t, {
    change: (work) => writeFileSync(join(work, "image-arm64.id"), sha("another image")),
  });
  assert.equal(status, 1);
  assert.match(stderr, /image-arm64\.tar is not the image that was tested/);
  assert.deepEqual(wrote, []);
});

test("nothing is pushed when a file is missing", (t) => {
  for (const name of ["image-amd64.id", "image-arm64.tar", "image-source.tar"]) {
    const { status, wrote } = publish(t, { change: (work) => rmSync(join(work, name)) });
    assert.notEqual(status, 0, name);
    assert.deepEqual(wrote, [], name);
  }
});

test("nothing is pushed when the version exists, or when the registry does not say", (t) => {
  const exists = publish(t, { inspect: "echo '{}'" });
  assert.equal(exists.status, 1);
  assert.match(exists.stderr, /wrapt-thread:2027\.01\.01\.1 exists already/);
  assert.deepEqual(exists.wrote, []);
  const silent = publish(t, { inspect: 'echo "connection refused" >&2; exit 1' });
  assert.equal(silent.status, 1);
  assert.match(silent.stderr, /connection refused/);
  assert.deepEqual(silent.wrote, []);
});

test("there is no version when a push fails", (t) => {
  const { status, wrote } = publish(t, { copy: 'case "$*" in *arm64*) exit 1 ;; esac' });
  assert.notEqual(status, 0);
  assert.equal(wrote.filter((l) => l.includes("imagetools create")).length, 0);
});
