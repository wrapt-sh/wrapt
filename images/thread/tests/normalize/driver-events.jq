# jq -S -s -f driver-events.jq: preserve protocol/event order and payloads, including text deltas,
# tool input/output, file changes, plans and approvals. Drop generated identifiers, clocks and token
# counts; session identity is checked independently by u-44. The mock supplies no rate-limit
# headers, so SDK window reports are not a deterministic model result. Keep limit_hit events.
# Accept null for the jq -n parse check.
def clean_ids:
  walk(if type == "object" then del(.event_id, .at, .turn, .msg_id, .call_id, .approval_id, .session_id, .nonce) else . end);
[ (. // [])[]
  | select(.t != "limit" or .signal != "window_report")
  | if .t == "event" and .event.kind == "usage" then
      .event.data |= del(.input, .cache_read, .cache_write, .output)
    else . end
  | clean_ids
]
