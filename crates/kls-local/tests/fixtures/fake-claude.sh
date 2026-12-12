#!/bin/sh
# Stands in for Claude Code in the tests: same arguments, same lines.
case "$1" in
--version) echo "2.1.346 (Claude Code)"; exit ;;
auth) echo '{"loggedIn":true}'; exit ;;
esac
echo "$@" >> args.log
env > env.log
say() { printf '%s\n' "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"$1\"}]}}"; }
read -r prompt
echo '{"type":"system","subtype":"init","session_id":"11111111-2222-4333-8444-555555555555","model":"fake-1"}'
case "$prompt" in
*write*)
	echo '{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Write","input":{"file_path":"note.txt","content":"ok"}}}'
	read -r answer
	case "$answer" in
	*'"behavior":"allow"'*) say "wrote it" ;;
	*) say "was told no" ;;
	esac
	;;
*hang*)
	sleep 300 &
	echo $! > child.pid
	say "busy"
	wait
	;;
*crash*)
	echo "the disk is full" >&2
	exit 3
	;;
*) say "hello" ;;
esac
echo '{"type":"result","subtype":"success","is_error":false,"result":"ok","modelUsage":{"fake-1":{"inputTokens":10,"outputTokens":2,"costUSD":0.5}}}'
# It ends when its input does, like the real one.
read -r rest
exit 0
