#!/bin/sh
# Every non-merge commit in a pull request must include a DCO Signed-off-by trailer.
# CI passes the commit range as $BASE_SHA and $HEAD_SHA.
set -eu

base="${1:-${BASE_SHA:-}}"
head="${2:-${HEAD_SHA:-}}"

if [ -z "$base" ] || [ -z "$head" ]; then
  echo "usage: $0 <base-sha> <head-sha> (or set BASE_SHA and HEAD_SHA)" >&2
  exit 1
fi

commits=$(git rev-list --no-merges "${base}..${head}")
if [ -z "$commits" ]; then
  echo "no non-merge commits to check in ${base}..${head}"
  exit 0
fi

missing=0
for sha in $commits; do
  if ! git log -1 --format='%(trailers:key=Signed-off-by,valueonly)' "$sha" |
    grep -Eq '^[^<>[:space:]][^<>]* <[^<>[:space:]]+@[^<>[:space:]]+>[[:space:]]*$'; then
    subject=$(git log -1 --format=%s "$sha")
    echo "missing DCO sign-off: ${sha} (${subject})" >&2
    missing=1
  fi
done

if [ "$missing" -ne 0 ]; then
  cat >&2 <<'EOF'

Every non-merge commit must include a Developer Certificate of Origin sign-off:
  Signed-off-by: Your Name <you@example.com>

See https://developercertificate.org/ and CONTRIBUTING.md for details.
To sign off your branch commits and update your pull request:
  git rebase --force-rebase --signoff upstream/main
  git push --force-with-lease
EOF
  exit 1
fi

echo "all commits in ${base}..${head} include a DCO Signed-off-by trailer"
