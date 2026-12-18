use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
fn main() {
    let p = "pelago_bufio_bench.tmp";
    {
        let mut w = BufWriter::new(File::create(p).unwrap());
        for i in 0..3000000i64 {
            w.write_all(b"the quick brown fox jumps\n").unwrap(); let _ = i;
        }
        w.flush().unwrap();
    }
    let mut r = BufReader::new(File::open(p).unwrap());
    let mut line = String::new();
    let (mut n, mut total) = (0i64, 0i64);
    loop {
        line.clear();
        if r.read_line(&mut line).unwrap() == 0 { break; }
        let t = line.trim_end_matches(|c| c == '\n' || c == '\r');
        n += 1;
        total += t.len() as i64;
    }
    std::fs::remove_file(p).unwrap();
    println!("{}\n{}", n, total);
}
