//! `asm` blocks through the real binary. The x86-64 programs run on that processor; the AArch64 one runs
//! there natively, or on x86-64 Linux under `qemu-aarch64` where it is installed.

use std::process::Command;

fn pelago(name: &str, args: &[&str], src: &str) -> (String, String, i32) {
    let dir = std::env::temp_dir().join(format!("pelago-asm-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("prog.pel");
    std::fs::write(&file, src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(args)
        .arg(&file)
        .current_dir(&dir)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

/// Operands of several widths and floats, pinned registers, a loop with a label, clobbered registers that
/// the program's own values would otherwise sit in, and a flag turned into a `bool`.
#[cfg(target_arch = "x86_64")]
const PROGRAM: &str = r#"
fn add_with_carry(a: uint64, b: uint64) -> (uint64, bool) {
    var sum = a
    var carry = false
    unsafe {
        asm x86_64 (sum!, b, carry!) {
            "add #sum, #b"
            "setc #carry"
        }
    }
    (sum, carry)
}

fn count(n: int) -> int {
    var i = n
    var total = 0
    var small: int8 = 100
    var f = 2.25
    unsafe {
        asm x86_64 (i!, total!, small!, f!) clobbers (rbx, r12, r13, r14, r15) {
            "mov rbx, 7"
            "mov r12, rbx"
            "again:"
            "add #total, #i"
            "dec #i"
            "jnz again"
            "add #small, 27"
            "addsd #f, #f"
        }
    }
    print(small)
    print(f)
    total
}

fn pinned(x: int) -> int {
    var out = 0
    unsafe {
        asm x86_64 (x in rax, out! in rcx) {
            "mov rcx, rax"
            "add rcx, rcx"
        }
    }
    out
}

/// The result lands in `rax`, where the block's own address for writing back is kept.
fn in_rax(x: int) -> int {
    var r = 0
    unsafe {
        asm x86_64 (x, r! in rax) {
            "mov rax, #x"
            "add rax, 1"
        }
    }
    r
}

/// An address operand, and memory written by the block.
fn through_memory(n: int) -> int {
    var out = 0
    unsafe {
        asm x86_64 (n, out!) {
            "push #n"
            "mov #out, qword ptr [rsp]"
            "add rsp, 8"
        }
    }
    out
}

fn main() {
    const a = 11
    const b = 22
    const c = 33
    const d = 44
    const e = 55
    var sum = 0
    for i of 0..3 {
        const k = i * 1000
        sum += count(10) + pinned(a + i) + a + b + c + d + e + k
    }
    print(sum)
    const r = add_with_carry(18446744073709551615, 2)
    print(r.0)
    print(r.1)
    print(in_rax(41))
    print(through_memory(1234))
}
"#;

#[cfg(target_arch = "x86_64")]
const OUTPUT: &str = "127\n4.5\n127\n4.5\n127\n4.5\n3732\n1\ntrue\n42\n1234\n";

#[cfg(target_arch = "x86_64")]
#[test]
fn asm_runs_optimised_and_not() {
    for (name, args) in [
        ("opt", vec!["run"]),
        ("noopt", vec!["run", "--no-opt"]),
        ("tier", vec!["run", "--tier=1"]),
    ] {
        let (out, err, code) = pelago(name, &args, PROGRAM);
        assert_eq!((out.as_str(), code), (OUTPUT, 0), "{args:?}: {err}");
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn asm_is_refused_by_the_interpreter() {
    let (_, err, code) = pelago("interp", &["run", "--interp"], PROGRAM);
    assert!(
        code != 0 && err.contains("`asm` needs native code"),
        "{err}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn asm_mistakes_are_compile_errors() {
    let cases = [
        ("fn main() { asm x86_64 { \"nop\" } }", "`asm` is unsafe"),
        (
            "fn main() { unsafe { asm x86_64 { \"syscall\" } } }",
            "add it to `clobbers`",
        ),
        (
            "fn main() { const k = 1; unsafe { asm x86_64 (k!) { \"inc #k\" } } }",
            "`k` is a `const`",
        ),
        (
            "fn main() { unsafe { asm x86_64 (s = \"t\") { \"nop\" } } }",
            "cannot be in a register",
        ),
        (
            "@noalloc fn f() { unsafe { asm x86_64 { \"nop\" } } }\nfn main() { f() }",
            "has an `asm` block",
        ),
        (
            "fn main() { unsafe { asm aarch64 { \"nop\" } } }",
            "the target is x86_64",
        ),
    ];
    for (i, (src, want)) in cases.iter().enumerate() {
        let (out, err, code) = pelago(&format!("bad{i}"), &["check"], src);
        assert!(code != 0 && format!("{out}{err}").contains(want), "{err}");
    }
}

const ARM_PROGRAM: &str = r#"
fn add_with_carry(a: uint64, b: uint64) -> (uint64, bool) {
    var sum = a
    var carry = false
    unsafe {
        asm aarch64 (inout sum, in b, out carry) {
            "adds #sum, #sum, #b"
            "cset #carry, cs"
        }
    }
    (sum, carry)
}

fn count(n: int) -> int {
    var i = n
    var total = 0
    var small: int8 = 100
    var f = 2.25
    unsafe {
        asm aarch64 (i!, total!, small!, f!) clobbers (x16, x17, x19, x20, d8, x9) {
            "mov x19, 7"
            "mov x20, x19"
            "fmov d8, #f"
            "again:"
            "add #total, #total, #i"
            "subs #i, #i, 1"
            "b.ne again"
            "add #small, #small, 27"
            "fadd #f, #f, d8"
        }
    }
    print(small)
    print(f)
    total
}

fn in_x16(x: int) -> int {
    var r = 0
    unsafe {
        asm aarch64 (x, r! in x16) {
            "add x16, #x, 1"
        }
    }
    r
}

fn through_memory(n: int) -> int {
    var out_ = 0
    unsafe {
        asm aarch64 (n, out_!) {
            "str #n, [sp, -16]!"
            "ldr #out_, [sp], 16"
        }
    }
    out_
}

fn main() {
    const a = 11
    const b = 22
    const c = 33
    const d = 44
    const e = 55
    var sum = 0
    for i of 0..3 {
        const k = i * 1000
        sum += count(10) + a + b + c + d + e + k
    }
    print(sum)
    const r = add_with_carry(18446744073709551615, 2)
    print(r.0)
    print(r.1)
    print(in_x16(41))
    print(through_memory(1234))
}
"#;

const ARM_OUTPUT: &str = "127\n4.5\n127\n4.5\n127\n4.5\n3660\n1\ntrue\n42\n1234\n";

#[test]
fn asm_runs_on_aarch64() {
    let native = cfg!(target_arch = "aarch64");
    let emulated = cfg!(all(target_os = "linux", target_arch = "x86_64"))
        && Command::new("qemu-aarch64")
            .arg("-version")
            .output()
            .is_ok();
    if !native && !emulated {
        return;
    }
    let dir = std::env::temp_dir().join(format!("pelago-asm-{}-arm", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("prog.pel");
    std::fs::write(&file, ARM_PROGRAM).unwrap();
    // The native target needs no `--arch`, which macOS does not take.
    let arch: &[&str] = if native { &[] } else { &["--arch=aarch64"] };
    for level in [&[] as &[&str], &["--no-opt"]] {
        let exe = dir.join(format!("prog{}", std::env::consts::EXE_SUFFIX));
        let built = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .arg("build")
            .args(arch)
            .args(level)
            .arg("-o")
            .arg(&exe)
            .arg(&file)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let mut run = if native {
            Command::new(&exe)
        } else {
            let mut c = Command::new("qemu-aarch64");
            c.arg(&exe);
            c
        };
        let out = run.output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            ARM_OUTPUT,
            "{level:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
