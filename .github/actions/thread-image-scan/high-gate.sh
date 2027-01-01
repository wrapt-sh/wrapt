#!/usr/bin/env bash
# high-gate.sh <grype.json>: fails on a weakness "High" that has a fix, when it is in what the thread image pins
# itself: the Ubuntu packages, Node and Go. There a newer version in images/thread/versions.toml always helps. What
# other programs bring along (npm, git-lfs, Docker's plugins) waits for their makers, so only "Critical" stops there,
# which is Grype's own gate (images/thread/grype.yaml).
set -euo pipefail
report="${1:?usage: high-gate.sh <grype.json>}"
found="$(jq -er '
  if (.matches | type) != "array" then error("this is not a report of Grype") else . end
  | [.matches[]
      | select(.vulnerability.severity == "High" or .vulnerability.severity == "Critical")
      | select(.vulnerability.fix.state == "fixed")
      | select(.artifact.type == "deb" or (.artifact.type == "binary" and (.artifact.name | IN("node", "go"))))
      | "\(.vulnerability.id)  \(.artifact.name) \(.artifact.version)  fix \(.vulnerability.fix.versions | join(","))  \(.artifact.locations[0].path)"]
  | unique | join("\n")' "$report")"
[ -n "$found" ] || exit 0
printf '%s\n' "$found"
exit 1
