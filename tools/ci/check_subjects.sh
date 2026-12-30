#!/usr/bin/env bash
# Checks the pull request title (TITLE) and the subjects of its commits (RANGE) against
# docs/contributing/commits.md. The title becomes the commit on main when the pull request is squashed.
set -euo pipefail

types='feat|fix|perf|refactor|docs|test|chore|ci|build|revert'
pattern="^($types)(\([a-z0-9._/-]+\))?!?: [^A-Z].*[^.]$|^Revert \""
bad=0

check() {
  if ! printf '%s\n' "$2" | grep -Eq "$pattern"; then
    echo "::error::$1: \"$2\" is not a conventional commit subject (see docs/contributing/commits.md)"
    bad=1
  fi
}

check "pull request title" "$TITLE"
subjects=$(git log --no-merges --format='%h %s' "$RANGE")
while IFS= read -r line; do
  [ -n "$line" ] && check "${line%% *}" "${line#* }"
done <<< "$subjects"
exit $bad
