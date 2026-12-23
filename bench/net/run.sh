#!/bin/sh
# Echo servers in Pelago, Go and Tokio under the same load. Run from the repository root; needs Go and Cargo.
set -e
here=$(cd "$(dirname "$0")" && pwd)
out=$(mktemp -d)
cargo build --release -q
pelago=$PWD/target/release/pelago
(cd "$here/rust" && CARGO_TARGET_DIR="$out/rust" cargo build --release -q)
(cd "$here" && go build -o "$out/go" echo.go)
"$pelago" build -o "$out/pel4" "$here/echo.pel"
sed 's/print(workers(4))/print(workers(1))/' "$here/echo.pel" > "$out/one.pel"
"$pelago" build -o "$out/pel1" "$out/one.pel"
cp "$out/rust/release/tkecho" "$out/tokio"
ulimit -n 20000
for conf in "100 64" "1000 64" "10000 64" "1 65536"; do
  for s in pel1:7001 pel4:7001 go:7002 tokio:7003; do
    name=${s%:*}
    "$out/$name" >/dev/null 2>&1 & pid=$!
    sleep 0.5
    echo "$name $("$out/rust/release/load" "${s#*:}" ${conf% *} 8 ${conf#* } $pid)"
    kill $pid; wait $pid 2>/dev/null || true
    sleep 1
  done
done
rm -rf "$out"
