//! load <port> <connections> <seconds> <message bytes> <server pid>
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

fn rss(pid: &str) -> u64 {
    let s = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let l = s.lines().find(|l| l.starts_with("VmRSS")).unwrap();
    l.split_whitespace().nth(1).unwrap().parse().unwrap()
}

#[tokio::main(worker_threads = 2)]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (port, n, secs, size): (u16, usize, u64, usize) =
        (a[1].parse().unwrap(), a[2].parse().unwrap(), a[3].parse().unwrap(), a[4].parse().unwrap());
    let before = rss(&a[5]);
    let mut all = Vec::new();
    let started = Instant::now();
    for _ in 0..n {
        all.push(TcpStream::connect(("127.0.0.1", port)).await.unwrap());
    }
    for c in &all {
        c.set_nodelay(true).unwrap();
    }
    let connect = started.elapsed();
    let stop = Arc::new(Instant::now() + Duration::from_secs(secs));
    let tasks: Vec<_> = all
        .into_iter()
        .map(|mut c| {
            let stop = stop.clone();
            tokio::spawn(async move {
                let out = vec![7u8; size];
                let mut back = vec![0u8; size];
                let mut lat = Vec::new();
                while Instant::now() < *stop {
                    let t = Instant::now();
                    let (mut r, mut w) = c.split();
                    let (x, y) = tokio::join!(w.write_all(&out), r.read_exact(&mut back));
                    x.unwrap();
                    y.unwrap();
                    lat.push(t.elapsed().as_micros() as u32);
                }
                (lat, c)
            })
        })
        .collect();
    tokio::time::sleep(Duration::from_secs(secs.saturating_sub(1))).await;
    let during = rss(&a[5]);
    let mut lat = Vec::new();
    let mut keep = Vec::new();
    for t in tasks {
        let (l, c) = t.await.unwrap();
        lat.extend(l);
        keep.push(c);
    }
    lat.sort();
    let rate = lat.len() as f64 / secs as f64;
    println!(
        "conns={n} size={size} rps={:.0} MB/s={:.0} p99_us={} KiB/conn={:.1} connect_ms={}",
        rate,
        rate * size as f64 / 1e6,
        lat[lat.len() * 99 / 100],
        (during.saturating_sub(before)) as f64 / n as f64,
        connect.as_millis()
    );
}
