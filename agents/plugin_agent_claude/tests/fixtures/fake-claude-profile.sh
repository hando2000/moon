#!/bin/sh
# Fake Claude Code for runs with a RunProfile. The profile's own environment picks what it does:
# FAKE_LOG is where it records what it was given, FAKE_SETTINGS how it answers get_settings and
# FAKE_TURN how it plays the turn.
if [ "$1" = --version ]; then
  echo "2.1.287 (Claude Code)"
  exit 0
fi
for argument in "$@"; do printf '%s\0' "$argument"; done >"$FAKE_LOG/arguments"
env >"$FAKE_LOG/environment"
settings=null
previous=
for argument in "$@"; do
  [ "$previous" = --settings ] && settings=$argument
  previous=$argument
done

emit() { printf '%s\n' "$1"; }
ask() {
  emit "{\"type\":\"control_request\",\"request_id\":\"$1\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"$2\",\"input\":$3}}"
  read -r reply
  printf '%s\n' "$reply" >>"$FAKE_LOG/replies"
}
answer_settings() {
  emit "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"moon-run-settings\",\"response\":{\"effective\":$1}}}"
}
finish() {
  emit '{"type":"result","subtype":"success","result":"done","errors":[],"usage":{"input_tokens":12,"output_tokens":3},"session_id":"sess-profile"}'
}

while IFS= read -r line; do
  printf '%s\n' "$line" >>"$FAKE_LOG/stdin"
  case "$line" in
  *'"subtype":"get_settings"'*)
    case "$FAKE_SETTINGS" in
    drops-a-key) answer_settings "$(printf '%s' "$settings" | sed 's/"failIfUnavailable":true,//; s/,"failIfUnavailable":true//')" ;;
    drops-the-rules) answer_settings "$(printf '%s' "$settings" | sed 's/"deny":\[[^]]*\]/"deny":[]/')" ;;
    refuses) emit '{"type":"control_response","response":{"subtype":"error","request_id":"moon-run-settings","error":"unsupported"}}' ;;
    exits)
      echo "sandbox required but unavailable" >&2
      exit 1
      ;;
    silent) ;;
    *) answer_settings "$settings" ;;
    esac
    ;;
  *'"type":"user"'*)
    case "$FAKE_TURN" in
    asks)
      ask read Read '{"file_path":"/elsewhere/notes.md"}'
      ask glob Glob '{"pattern":"**/*.rs","path":"/elsewhere"}'
      ask grep Grep '{"pattern":"key","path":"/elsewhere"}'
      ask search WebSearch '{"query":"rust"}'
      ask network SandboxNetworkAccess '{"host":"example.com"}'
      ask push Bash '{"command":"git push"}'
      ;;
    limit)
      emit '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1798534800,"rateLimitType":"five_hour"}}'
      ;;
    signed-out)
      emit '{"type":"assistant","message":{"content":[]},"error":"authentication_failed"}'
      ;;
    esac
    finish
    exit 0
    ;;
  esac
done
