#!/bin/sh
# A CLI for runs with a profile. It writes every line it receives to FAKE_LOG and behaves as
# FAKE_SCENARIO says.
case "$1" in --version) echo "codex-cli 0.180.0"; exit 0 ;; esac

emit() { printf '%s\n' "$1"; }
reply() { emit "{\"id\":$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/'),\"result\":$1}"; }
next() { read -r line || exit 0; printf '%s\n' "$line" >> "$FAKE_LOG"; }
done_turn() { emit '{"method":"turn/completed","params":{"threadId":"th","turn":{"id":"t1","status":"completed"}}}'; }

opened='{"thread":{"id":"th"},"activePermissionProfile":{"id":"moon"},"sandbox":{"networkAccess":false},"instructionSources":[],"isolatedDynamicTools":true}'

while :; do
  next
  case "$line" in
    *'"method":"initialize"'*) reply '{}' ;;
    *'"method":"config/read"'*) reply '{"config":{"mcp_servers":{"theirs":{}}}}' ;;
    *'"method":"thread/resume"'*)
      if [ "$FAKE_SCENARIO" = resume-fails ]; then
        emit "{\"id\":$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/'),\"error\":{\"code\":-32600,\"message\":\"rollout not found\"}}"
      else
        reply "$opened"
      fi ;;
    *'"method":"thread/start"'*)
      if [ "$FAKE_SCENARIO" = wide-open ]; then
        reply '{"thread":{"id":"th"},"activePermissionProfile":{"id":":workspace"}}'
      else
        reply "$opened"
      fi ;;
    *'"method":"turn/start"'*)
      reply '{"turn":{"id":"t1"}}'
      case "$FAKE_SCENARIO" in
        questions)
          emit '{"method":"item/started","params":{"threadId":"th","item":{"type":"fileChange","id":"f1","changes":[{"path":"/outside/b.txt","kind":{"type":"add"}}]}}}'
          emit '{"id":100,"method":"item/fileChange/requestApproval","params":{"threadId":"th","itemId":"f1"}}'
          next
          emit '{"id":101,"method":"mcpServer/elicitation/request","params":{"serverName":"other","mode":"form","message":"Allow?","_meta":{"codex_approval_kind":"mcp_tool_call","connector_name":"moon","tool_name":"finish"},"requestedSchema":{"type":"object","properties":{}}}}'
          next
          emit '{"id":102,"method":"item/commandExecution/requestApproval","params":{"threadId":"th","itemId":"c1","command":"curl example.com"}}'
          next ;;
        tool-call)
          emit '{"id":100,"method":"item/tool/call","params":{"threadId":"th","callId":"c1","tool":"set_thread","arguments":{"to":"pause"}}}'
          next ;;
      esac
      done_turn ;;
  esac
done
