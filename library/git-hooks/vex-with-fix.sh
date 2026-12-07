# A branch whose commits fix a vulnerability also carries the VEX document
# that says so (.vulnesis/vex/*.json or .vulnetix/vex/*.json).
remote=${1:-origin}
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
fix='(^|[^A-Za-z])(CVE-[0-9]{4}-[0-9]{4,}|GHSA(-[0-9a-z]{4}){3})|^[0-9a-f]+ (fix\(security\)|security(\([^)]*\))?)!?:'
bad=0
for tip in $(tips); do
  fixes=$(git log --format='%h %s%n%b' "$tip" --not --remotes | grep -E "$fix" | head -n 5)
  [ -n "$fixes" ] || continue
  # An earlier push of this branch may have brought the document.
  base=$(git merge-base "$tip" "refs/remotes/$remote/HEAD" 2>/dev/null)
  {
    git log --name-only --format= "$tip" --not --remotes
    [ -z "$base" ] || git diff --name-only "$base" "$tip"
  } | grep -qE '(^|/)\.(vulnesis|vulnetix)/vex/.*\.json$' && continue
  bad=1
  echo "keleustes: this push fixes a vulnerability but has no VEX document in .vulnesis/vex/ or .vulnetix/vex/:" >&2
  echo "$fixes" | sed 's/^/  /' >&2
done
exit $bad
