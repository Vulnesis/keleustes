# Every commit this push sends carries a signature. Whether the signature
# is good is the forge's answer to give: it holds everyone's keys.
tips() {
  seen=0
  if [ ! -t 0 ]; then
    while read -r _ sha _ _; do
      seen=1
      case "$sha" in *[!0]*) echo "$sha" ;; esac
    done
  fi
  [ "$seen" = 1 ] || git rev-parse HEAD
}
unsigned=$(
  for tip in $(tips); do
    git rev-list "$tip" --not --remotes
  done | sort -u | while read -r c; do
    git cat-file commit "$c" | sed '/^$/q' | grep -q '^gpgsig' || git log -1 --format='  %h %s' "$c"
  done
)
[ -z "$unsigned" ] && exit 0
echo "keleustes: these commits are not signed:" >&2
echo "$unsigned" >&2
echo "Sign them with: git rebase --exec 'git commit --amend --no-edit -S' <commit before the first>" >&2
exit 1
