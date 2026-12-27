# Input: an array of mock request records. Never print model credentials or entire request bodies.
(. // [])[] | {
  method, path, scenario, step, answered, scenario_error, content_encoding,
  body_type:(.body|type),
  authorization_present,
  authorization_test_token: (if .path == "/mcp" then .authorization_test_token else null end),
  offered_tools: [ (if (.body|type)=="object" then .body.tools[]? else empty end) |
    if .type == "namespace" then .name as $ns | .tools[]? | ($ns + "." + .name)
    else (.name // .type) end
  ]
}
