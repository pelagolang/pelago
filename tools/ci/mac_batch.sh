#!/usr/bin/env bash
# Tests several pull requests on macOS in one run: merges them onto main and pushes the result to the
# `claude/ci/mac-batch` branch, which starts `.github/workflows/mac.yml`.
# Usage: tools/ci/mac_batch.sh <pr number>...
set -euo pipefail

[ $# -gt 0 ] || { echo "usage: $0 <pr number>..." >&2; exit 2; }
branch=claude/ci/mac-batch
tmp="$(mktemp -d)"
trap 'git worktree remove --force "$tmp" 2>/dev/null || true' EXIT

git fetch -q origin main
git worktree add -q --detach "$tmp" origin/main
for pr in "$@"; do
  git -C "$tmp" fetch -q origin "pull/$pr/head"
  git -C "$tmp" merge -q --no-ff -m "chore(ci): batch #$pr for the mac run" FETCH_HEAD ||
    { echo "#$pr conflicts with the batch: leave it out or rebase it" >&2; exit 1; }
done
# The branch is scratch space, rebuilt from main every time.
git -C "$tmp" push -f origin "HEAD:refs/heads/$branch"
echo "pushed $branch with: $*"
