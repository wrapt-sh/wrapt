# Normalizer for `claude -p --output-format stream-json --verbose` (plan D13). Run with `jq -S -s -f`.
# Keeps what a Claude Code release can change about the contract: the init event (model, permission
# mode, tools, skills, MCP servers, plugins), the order of assistant and user events with their text,
# tool names, tool input keys and tool results, and the result event's turn count and text.
# Drops ids, timestamps, durations, costs, token counts, session ids, paths and the version string.
# A server other than the Wrapt one would be shown as "registered" (its status depends on the machine).
def text_of: if type == "array" then map(.text // "") | join("") else tostring end;
def blocks: (.message.content // []) | map(
  if .type == "text" then {text: .text}
  elif .type == "tool_use" then {tool_use: .name, input_keys: (.input | keys)}
  elif .type == "tool_result" then {tool_result: (.content | text_of), is_error: (.is_error // false)}
  else {type: .type} end);
. as $all
| {
    init: ($all | map(select(.type == "system" and .subtype == "init")) | first
      | {
          model,
          permissionMode,
          output_style,
          tools: (.tools | sort),
          skills: (.skills | sort),
          mcp_servers: (.mcp_servers | map({name, status: (if (.name | test("wrapt")) then .status else "registered" end)}) | sort_by(.name)),
          plugins: (.plugins | map(.source) | sort)
        }),
    events: [$all[] | select(.type == "assistant" or .type == "user") | {type, content: blocks}],
    result: ($all | map(select(.type == "result")) | last
      | {subtype, is_error, num_turns, stop_reason, terminal_reason, result, permission_denials: (.permission_denials | length)})
  }
