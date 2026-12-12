#!/bin/sh
# Stands in for Claude Code's window in the tests: it draws, asks, reads keys
# and keeps the same kind of transcript.
id=$2
echo "$@" >>args.log
env >env.log
file=$PWD/../../.claude/projects/repo/$id.jsonl
mkdir -p "$(dirname "$file")"
stty raw -echo
esc=$(printf '\033')
cr=$(printf '\r')
key() { dd bs=1 count=1 2>/dev/null; }
line() {
	got=
	while c=$(key) && [ "$c" != "$cr" ]; do
		[ -n "$c" ] || exit 0
		got=$got$c
		case $c in "$esc") ;; *) printf %s "$c" ;; esac
	done
}
clear() { printf '\033[2J\033[H'; }
said() { printf '{"type":"%s","message":{"role":"%s","id":"m%s","model":"fake-1","stop_reason":"%s","content":[{"type":"text","text":"%s"}],"usage":{"input_tokens":10,"output_tokens":2}}}\n' "$1" "$1" "$n" "$3" "$2" >>"$file"; }
if [ -e ask-trust ]; then
	clear
	printf 'Do you trust it?\r\n> 1. No, exit\r\n  2. Yes, I trust this folder\r\n'
	[ "$(key)$(key)$(key)" = "$esc[B" ] || exit 1
	line
fi
n=0
if [ -e slow ]; then
	# It draws its input and loses what is typed before it listens.
	printf '\033[?2004hready\r\n> '
	for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22; do key >/dev/null; done
fi
while :; do
	clear
	printf '\033[?2004hready\r\n> '
	line
	text=$(printf %s "$got" | sed "s/$esc\[20[01]~//g")
	[ "$text" = /exit ] && exit 0
	n=$((n + 1))
	[ "$text" = "drop it" ] && continue
	said user "$text" ""
	case "$text" in
	*write*)
		clear
		printf 'Do you want to create note.txt?\r\n> 1. Yes\r\n  2. Yes, always\r\n  3. No\r\n\r\nEsc to cancel\r\n'
		if [ "$(key)" = 1 ]; then a="wrote it"; else a="was told no"; fi
		clear
		said assistant "$a" end_turn
		;;
	*hang*)
		sleep 300 &
		echo $! >child.pid
		printf 'busy\r\n'
		wait
		;;
	*crash*)
		printf 'the disk is full\r\n'
		exit 3
		;;
	*) said assistant hello end_turn ;;
	esac
done
