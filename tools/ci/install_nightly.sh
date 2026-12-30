#!/usr/bin/env bash
# Installs the newest nightly of a tool for Linux x86-64: install_nightly.sh pelago|islet
# It reads releases with the job's token: without one, shared runners hit GitHub's rate limit.
set -euo pipefail

tool=$1
repo=pelagolang/$tool
dir=$(mktemp -d)
archive=$(gh release view nightly -R "$repo" --json assets --jq '.assets[].name' |
  grep -- '-x86_64-linux\.tar\.gz$' | sort -V | tail -n 1)
version=${archive#"$tool"-}
sums=SHA256SUMS-${version%-x86_64-linux.tar.gz}
gh release download nightly -R "$repo" -D "$dir" -p "$archive" -p "$sums"
(cd "$dir" && grep "  $archive\$" "$sums" | sha256sum -c -)
mkdir -p "$dir/out"
tar -xzf "$dir/$archive" -C "$dir/out"
binary=$(find "$dir/out" -type f -name "$tool" | head -n 1)
dirname "$binary" >> "$GITHUB_PATH"
echo "installed $archive"
