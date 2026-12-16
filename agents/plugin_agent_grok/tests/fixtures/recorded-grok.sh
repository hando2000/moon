#!/bin/sh
fixture="$(dirname "$0")/grok-recording.jsonl"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed 's/.*"id":\([0-9]*\).*/\1/')
  case "$line" in
    *'"method":"initialize"'*) sed -n '1,2p' "$fixture" | sed "s/\"id\":1/\"id\":$id/" ;;
    *'"method":"session/new"'*) sed -n '3,4p' "$fixture" | sed "s/\"id\":2/\"id\":$id/" ;;
    *'"method":"session/prompt"'*) sed -n '5,$p' "$fixture" | sed "s/\"id\":3/\"id\":$id/" ;;
    *'"method":"session/set_mode"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
  esac
done
