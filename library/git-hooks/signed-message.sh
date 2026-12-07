# Commit signing is on, and the message follows the trailer policy:
#   git config --add keleustes.requireTrailer Signed-off-by
#   git config --add keleustes.refuseTrailer Co-authored-by
msg=${1:-$(git rev-parse --git-path COMMIT_EDITMSG)}
bad=0
say() { echo "keleustes: $1" >&2; bad=1; }
if [ "$(git config --type=bool --get commit.gpgsign 2>/dev/null)" != true ]; then
  say "commit signing is off; turn it on with: git config commit.gpgsign true"
fi
has=$(git interpret-trailers --parse "$msg" 2>/dev/null | cut -d: -f1 | tr '[:upper:]' '[:lower:]')
for t in $(git config --get-all keleustes.requireTrailer | tr '[:upper:]' '[:lower:]'); do
  echo "$has" | grep -qxF -- "$t" || say "the message needs a $t trailer"
done
for t in $(git config --get-all keleustes.refuseTrailer | tr '[:upper:]' '[:lower:]'); do
  if echo "$has" | grep -qxF -- "$t"; then say "the message may not have a $t trailer"; fi
done
exit $bad
