#!/usr/bin/env bash
# u-46-codex-code-mode: Codex runs a command with a model it knows. These models write a script that calls the
# tools, and Codex runs it in a program of its own next to it, codex-code-mode-host. Without that program Codex still
# answers, and says that it did the work. So this looks at the file that the command writes, not at the answer.
# The model is the default one of the committed image catalog; the vendor is the mock (as in u-41-codex).
# shellcheck source=../lib.sh
# shellcheck disable=SC2016  # single-quoted scripts run inside the container
source "$(dirname "$0")/../lib.sh"

model="$(jq -r '.agents[] | select(.agent == "codex") | .default_model' "$TESTS_DIR/../../../crates/modules/threads/impl/src/service/catalog/pinned.json")"
mock="$(start_mock mock46)" || { t_fail "start the mock"; t_done; }
url="$(mock_url "$mock")"
c="$(u_start codex-code-mode --network "$NET" --tmpfs /run/wrapt/codex-auth:rw,uid=1000,gid=1000,mode=0700)" || { t_fail "start container"; t_done; }
u_prepare "$c" >/dev/null 2>&1 || t_fail "u_prepare" "$(u_prepare "$c" 2>&1)"

out="$(docker exec -u dev -w /data/workspace -e HOME=/data/home -e MOCK_LLM_KEY=fictional-mock-key-AG1-TEST "$c" \
  codex exec --json --skip-git-repo-check -c model_provider=mock -c "model=$model" \
  -c "model_providers.mock={name=\"mock\",base_url=\"$url/v1\",wire_api=\"responses\",env_key=\"MOCK_LLM_KEY\"}" \
  '[[scenario:codex-code-mode]] Write the proof file and report.' </dev/null 2>&1)"
t_eq "codex exec with the model $model exits 0" "0" "$?"
t_eq "the command ran: its file is there" "wrapt-code-mode" "$(docker exec "$c" cat /data/workspace/code-mode.txt 2>/dev/null)"
t_eq "Codex has no complaint" "" "$(jq -Rr 'fromjson? | select(.item.type? == "error") | .item.message' <<<"$out" | sort -u)"
t_eq "the model offered no other way to run a command" "exec" \
  "$(mock_requests "$mock" | jq -rs '[.[] | select(.scenario == "codex-code-mode") | .body.input[]? | select(.type == "additional_tools") | .tools[]? | (.tools // [.])[] | .name | select(. == "exec" or . == "exec_command" or . == "shell" or . == "shell_command")] | unique | join(",")')"
t_done
