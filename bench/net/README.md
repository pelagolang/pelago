# Echo server benchmark

`sh bench/net/run.sh` runs echo servers written with `std.net`, Go's `net` and Tokio under one load tool
(`rust/src/bin/load.rs`). `TCP_NODELAY` is on everywhere. The target in the design is within 10% of the better of
Go and Tokio.

Measured on 2026-12-29 on a 4-CPU Linux x86-64 cloud machine, client and server on the same machine, one
8-second run each. `p99` is the slowest 1% of round trips; memory is the growth of the server's resident size
per connection. `pel1` is Pelago with one worker (the default), `pel4` with four.

| Load | Server | Requests/s | p99 | KiB/connection |
|---|---|---|---|---|
| 100 connections, 64 B | pel1 | 354,557 | 0.4 ms | 8.3 |
|  | pel4 | 396,087 | 0.4 ms | 8.3 |
|  | Go | 436,802 | 0.6 ms | 10.0 |
|  | Tokio | 411,504 | 0.4 ms | 6.6 |
| 1,000 connections, 64 B | pel1 | 281,645 | 4.0 ms | 8.3 |
|  | pel4 | 377,440 | 3.1 ms | 8.2 |
|  | Go | 482,449 | 9.7 ms | 7.7 |
|  | Tokio | 486,557 | 8.2 ms | 4.9 |
| 10,000 connections, 64 B | pel1 | 150,216 | 76 ms | 8.3 |
|  | pel4 | 205,351 | 65 ms | 8.3 |
|  | Go | 339,303 | 128 ms | 7.3 |
|  | Tokio | 392,609 | 116 ms | 4.8 |
| 1 connection, 64 KiB | pel1 | 775 MB/s | 0.12 ms | |
|  | pel4 | 739 MB/s | 0.16 ms | |
|  | Go | 629 MB/s | 0.15 ms | |
|  | Tokio | 721 MB/s | 0.13 ms | |

Single runs vary a lot, and the machines differ between sessions: compare rows of one run only.

The target (within 10% of the better of Go and Tokio) is met for bulk transfer, and by four workers at 100
connections. It is not met with many connections: at 10,000 four workers reach about 55% and one about 40%.
