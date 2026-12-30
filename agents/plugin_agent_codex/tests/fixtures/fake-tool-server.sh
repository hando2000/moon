#!/bin/sh
# Moon's tool server with one tool.
while read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) result='{"protocolVersion":"2025-06-18","capabilities":{}}' ;;
    *'"method":"tools/list"'*) result='{"tools":[{"name":"set_thread","description":"Set a thread aside.","inputSchema":{"type":"object"}}]}' ;;
    *'"method":"tools/call"'*) printf '%s\n' "$line" >> "$FAKE_LOG"; result='{"content":[{"type":"text","text":"Paused."}]}' ;;
    *) continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
done
