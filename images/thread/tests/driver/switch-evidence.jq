# Gate part 2: inspect actual model conversations, not scenario markers inside title prompts.
def message_texts:
  .content | if type=="string" then [.] elif type=="array" then map(.text? // empty) else [] end;
def message_text: message_texts | join("\n");
def conversation:
  if (.body|type)!="object" then []
  elif (.body.messages|type)=="array" then .body.messages
  elif (.body.input|type)=="array" then .body.input
  elif (.body.input|type)=="string" then [{role:"user",content:.body.input}]
  else [] end;
def latest_user_message: [conversation[] | select(.role?=="user")] | last // {};
def switch_turn_requests($scenario):
  [.[] | select(.scenario==$scenario and .method=="POST" and
    (.path=="/v1/messages" or .path=="/v1/responses")) |
    # Claude may append reminder blocks to the same user message. Match the question's own
    # text block; Codex's title instructions and embedded question share a different block.
    select(any(latest_user_message | message_texts[];
      .==("[[scenario:"+$scenario+"]] what is the code word?") or
      .==("[[scenario:"+$scenario+"]] what is the code word")))];
def switch_history_sent($scenario; $word):
  switch_turn_requests($scenario) | length>0 and all(.[];
    any(conversation[]; .role?=="user" and (message_text|contains("remember the code word "+$word))));
def switch_request_summary($scenario; $word):
  [.[] | select(.scenario==$scenario) | {
    method,path,scenario,status,answered,content_encoding,
    body_type:(.body|type),
    previous_response_id:(if (.body|type)=="object" then .body.previous_response_id else null end),
    user_messages:([conversation[] | select(.role?=="user")]|length),
    is_console_question:([.] | switch_turn_requests($scenario) | length>0),
    history_word_present:any(conversation[]; .role?=="user" and (message_text|contains("remember the code word "+$word)))
  }];

# Rollout input is already restricted to new bytes in this session file. Correlate the actual
# user turn, task_complete and notify by turn id, and require this session's thread id. Title
# subthreads and completion records from other turns cannot satisfy the gate.
def codex_console_turn_done($sid; $word; $hooks):
  . as $rollout |
  any(.[]; .type=="event_msg" and .payload.type=="item_completed" and
    .payload.thread_id==$sid and .payload.item.type=="UserMessage" and
    (.payload.item|message_text|contains("what is the code word")) and
    (.payload.turn_id as $turn | $turn!=null and
      any($rollout[]; .type=="event_msg" and .payload.type=="task_complete" and
        .payload.turn_id==$turn and ((.payload.last_agent_message // "")|contains($word))) and
      any($hooks[]; .event=="codex-notify" and .payload.type=="agent-turn-complete" and
        .payload["thread-id"]==$sid and .payload["turn-id"]==$turn and
        ((.payload["last-assistant-message"] // "")|contains($word)))));
