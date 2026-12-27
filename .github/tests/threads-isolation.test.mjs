// The isolation tests are `#[ignore]`d, so only threads-isolation.yml runs them. A pull request
// that changes one of their sources must start it (ADR-0092, "The isolation tests in CI").
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const git = (...args) =>
  execFileSync("git", args, { encoding: "utf8" }).split("\n").filter(Boolean);
const workflow = readFileSync(".github/workflows/threads-isolation.yml", "utf8");
const patterns = workflow
  .slice(workflow.indexOf("    paths:"), workflow.indexOf("permissions:"))
  .split("\n")
  .flatMap((line) => line.match(/^ {6}- "(.+)"$/)?.[1] ?? []);
const matches = (pattern, file) =>
  new RegExp(
    `^${pattern
      .split("**")
      .map((part) => part.replace(/[.+()]/g, "\\$&").replaceAll("*", "[^/]*"))
      .join(".*")}$`,
  ).test(file);

test("a change to any source of the isolation tests starts the workflow", () => {
  const sandbox = "crates/sandbox/sandbox/tests";
  const sources = [
    // The 19 contract tests come from a macro of another crate.
    ...git("grep", "-l", "macro_rules! provider_contract_tests", "--", "*.rs"),
    // The binary, the two test modules and what they share.
    ...git("ls-files", `${sandbox}/sandbox/main.rs`, `${sandbox}/vm`),
    `${sandbox}/sandbox/vm_contract.rs`,
    `${sandbox}/sandbox/vm_containment.rs`,
    // What they test, and the host they run on.
    ...git("ls-files", "crates/sandbox/sandbox/src/local", "dev/threads-vm.sh", "dev/threads-vm"),
  ];
  assert.ok(sources.length > 15, `only ${sources.length} sources found`);
  assert.deepEqual(
    sources.filter((file) => !patterns.some((pattern) => matches(pattern, file))),
    [],
    "these files do not start threads-isolation.yml",
  );
});
