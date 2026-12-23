# Echo server benchmark

`sh bench/net/run.sh` runs echo servers written with `std.net`, Go's `net` and Tokio under one load tool
(`rust/src/bin/load.rs`). `TCP_NODELAY` is on everywhere. The target in the design is within 10% of the better of
Go and Tokio.

Measured on 2026-12-23 on a 4-CPU Linux x86-64 cloud machine, client and server on the same machine, one
8-second run each. `p99` is the slowest 1% of round trips; memory is the growth of the server's resident size
per connection. `pel1` is Pelago with one worker (the default), `pel4` with four.

| Load | Server | Requests/s | p99 | KiB/connection |
|---|---|---|---|---|
| 100 connections, 64 B | pel1 | 181,830 | 1.0 ms | 8.4 |
| | pel4 | 21,114 | 26.8 ms | 9.4 |
| | Go | 274,468 | 1.2 ms | 10.6 |
| | Tokio | 249,913 | 0.8 ms | 6.1 |
| 1,000 connections, 64 B | pel1 | 98,904 | 13.8 ms | 8.4 |
| | pel4 | 45,998 | 51.4 ms | 8.5 |
| | Go | 283,950 | 15.7 ms | 8.2 |
| | Tokio | 326,753 | 13.0 ms | 4.9 |
| 10,000 connections, 64 B | pel1 | 53,158 | 241 ms | 8.4 |
| | pel4 | 34,093 | 343 ms | 8.4 |
| | Go | 236,461 | 190 ms | 7.6 |
| | Tokio | 287,127 | 171 ms | 4.8 |
| 1 connection, 64 KiB | pel1 | 523 MB/s | 0.27 ms | |
| | pel4 | 551 MB/s | 0.26 ms | |
| | Go | 511 MB/s | 0.27 ms | |
| | Tokio | 507 MB/s | 0.28 ms | |

Single runs vary a lot: a second run gave pel1 220,689, 175,365 and 56,764 requests/s at 100, 1,000 and 10,000
connections (Go 291,301, 336,830 and 267,426), and pel4 only 7,563 at 10,000.

The target is met for bulk transfer and not for request rates: one worker reaches 66 to 76% of Go at 100 connections
and about 20% of the better of the two at 10,000, and four workers are slower than one.
