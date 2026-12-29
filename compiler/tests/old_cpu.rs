//! A default x86-64 build runs on a processor with nothing past SSE2: `qemu-x86_64 -cpu qemu64` raises `SIGILL` for
//! SSSE3, SSE4.1 and FMA3. Skipped where there is no `qemu-x86_64`.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::path::Path;
use std::process::Command;

#[test]
fn a_default_build_runs_on_a_baseline_processor() {
    if Command::new("qemu-x86_64")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("skipped: no qemu-x86_64");
        return;
    }
    let pelago = env!("CARGO_BIN_EXE_pelago");
    let dir = std::env::temp_dir().join(format!("pelago-old-cpu-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let programs = [
        (
            "float",
            "fn main() {\n    const x = 2.5\n    print(x.floor(), x.ceil(), x.round(), x.fma(1.5, 0.25))\n}\n",
        ),
        (
            "scan",
            "import std.regex\n\n@regex(\"(?<w>needle|thread|cotton)\")\nstruct word {\n    w: string\n}\n\nfn main() {\n    var text = \"\"\n    for _ in 0..20 { text += \"hay hay needle hay thread hay cotton \" }\n    var n = 0\n    for _ in wordFindAll(text) { n += 1 }\n    print(n)\n}\n",
        ),
    ];
    for (name, source) in programs {
        let src = dir.join(format!("{name}.pel"));
        std::fs::write(&src, source).unwrap();
        let exe = dir.join(name);
        let built = Command::new(pelago)
            .args(["build", "-o"])
            .arg(&exe)
            .arg(&src)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let new = run(&exe, "Haswell");
        let old = run(&exe, "qemu64");
        assert_eq!(new, old, "{name}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

fn run(exe: &Path, cpu: &str) -> String {
    let out = Command::new("qemu-x86_64")
        .args(["-cpu", cpu])
        .arg(exe)
        .output()
        .unwrap();
    assert!(out.status.success(), "{cpu}: {}", out.status);
    String::from_utf8(out.stdout).unwrap()
}
