# CI on pull requests

A pull request runs only the fast set on Linux x86-64: `check` (fmt, clippy, tests, release tool tests) and the
title lint. This keeps the queue short.

The slow jobs (`windows`, `arm`, `windows-arm`) run on every push to `main`, so a cross-platform
regression is caught right after the merge. They also run on a pull request that carries the **`full-ci`** label.

## Asking for the full CI

Add the `full-ci` label to the PR (sidebar, Labels, `full-ci`; or `gh pr edit <n> --add-label full-ci`).
The run starts at once. Use it for changes to `native/`, the runtime, threads, paths or anything platform specific.
Removing the label does not cancel the run; the next push runs the fast set only.

## Superseded runs

A new push to a PR cancels the older run of that PR. Runs on `main`, nightly and release runs are never cancelled.

## Required checks

Jobs skipped by the label rule count as passing, so a PR never waits on them. If a slow job fails on `main`
after a merge, fix it or revert the same day.

## macOS

No pull request starts a Mac by itself, and there is no label for it. Pull requests that need macOS are tested together:

```
tools/ci/mac_batch.sh 12 34 56
```

This merges them onto `main`, pushes the result to `claude/ci/mac-batch` and starts the `mac` workflow once. It runs on
GitHub's Mac, and on a paid Blacksmith Mac only if GitHub supplies none. If it fails, find the pull request at fault and
run the batch again. A hung test file is killed after a few minutes and the
other files still run. The workflow can also be started by hand (Actions, mac, Run workflow).

The nightly release build still builds the macOS binaries, on GitHub's Mac only. A tagged release may use Blacksmith.
