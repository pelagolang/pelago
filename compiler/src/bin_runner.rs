//! `pelago-runner`: what an executable built with `build --tiered` is, before the program is appended.

fn main() {
    let why = pelago::embed::run_self();
    eprintln!("{why}");
    std::process::exit(2);
}
