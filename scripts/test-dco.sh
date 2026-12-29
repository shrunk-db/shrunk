#!/bin/sh
# Exercise the checker without touching the index, branch, or working tree.
set -eu
export GIT_AUTHOR_NAME=Example GIT_AUTHOR_EMAIL=a@example.org
export GIT_COMMITTER_NAME=Example GIT_COMMITTER_EMAIL=a@example.org

check() {
  sha=$(printf '%s\n' "$2" | git commit-tree 'HEAD^{tree}' -p HEAD)
  result=reject
  if sh scripts/check-dco.sh HEAD "$sha" >/dev/null 2>&1; then result=accept; fi
  if [ "$result" != "$1" ]; then
    echo "expected $1 but got $result for $2" >&2
    exit 1
  fi
}
check reject 'example

Signed-off-by: Example <a@example.org>

This is just an example.'
check reject 'Signed-off-by: Example <a@example.org>'
check reject 'missing'
check reject 'bad

Signed-off-by: Example <bad>'
check accept 'correct

Signed-off-by: Example <a@example.org>'
check accept 'multiple

Signed-off-by: Example <a@example.org>
Reviewed-by: Someone <b@example.org>'
