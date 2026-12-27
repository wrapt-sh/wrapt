# Normalizer for `codex exec --json` (plan D13). Run with `jq -S -s -f`.
# Keeps the event order, item types, the final and intermediate messages, commands with their exit
# codes and output, MCP tool calls with server, tool, arguments and result text, and error items.
# Drops thread, turn and item ids and token usage.
def clean: with_entries(select(.value != null));
def item: .item | clean | del(.id) | (
  if .type == "mcp_tool_call" then
    {type, server, tool, arguments, status, error, result_text: ((.result.content // []) | map(.text // "") | join(""))}
  elif .type == "command_execution" then
    {type, command, status, exit_code, output: .aggregated_output}
  else . end) | clean;
[ .[] | if .type == "item.started" then empty
        elif .type == "item.completed" then {type, item: item}
        else {type} end ]
