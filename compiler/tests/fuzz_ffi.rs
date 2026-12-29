//! Random structs and argument lists passed to C and back: a Pelago program calling a library the
//! system's C compiler builds must print what the same calls print from C.
//!
//! `cargo test` runs a few seeds. For a longer run:
//! `PELAGO_FUZZ_FFI=200 PELAGO_FUZZ_SEED=1 cargo test --release --test fuzz_ffi`.
//! `PELAGO_FUZZ_ARM=1` adds the AArch64 build under `qemu-aarch64`, with the cross C compiler.
#![cfg(target_os = "linux")]

use std::fmt::Write;
use std::path::Path;
use std::process::Command;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Pelago name, C name, and the range of values to draw.
const SCALARS: [(&str, &str, i64, i64); 9] = [
    ("int8", "int8_t", -100, 100),
    ("int16", "int16_t", -1000, 1000),
    ("int32", "int32_t", -100_000, 100_000),
    ("int64", "int64_t", -1_000_000_000, 1_000_000_000),
    ("uint8", "uint8_t", 0, 255),
    ("uint16", "uint16_t", 0, 65535),
    ("uint32", "uint32_t", 0, 4_000_000),
    ("float32", "float", -200, 200),
    ("float64", "double", -200, 200),
];

#[derive(Clone, Copy)]
enum Field {
    Scalar(usize),
    Array(usize, u64),
    Struct(usize),
}

#[derive(Clone, Copy)]
enum Param {
    Scalar(usize),
    Struct(usize),
}

const STRUCTS: u64 = 12;
const FUNCTIONS: usize = 40;

fn scalar_value(r: &mut Rng, t: usize) -> String {
    let (name, _, lo, hi) = SCALARS[t];
    let n = lo + r.below((hi - lo) as u64) as i64;
    if name.starts_with("float") {
        format!("{n}.{}", ["0", "5", "25"][r.below(3) as usize])
    } else {
        n.to_string()
    }
}

/// A value of struct `s`, as a C initialiser and as a Pelago literal.
fn struct_value(r: &mut Rng, structs: &[Vec<Field>], s: usize) -> (String, String) {
    let mut c = Vec::new();
    let mut p = Vec::new();
    for (i, field) in structs[s].iter().enumerate() {
        match *field {
            Field::Scalar(t) => {
                let v = scalar_value(r, t);
                p.push(format!("f{i}: {v}"));
                c.push(v);
            }
            Field::Array(t, n) => {
                let v: Vec<String> = (0..n).map(|_| scalar_value(r, t)).collect();
                p.push(format!("f{i}: [{}]", v.join(", ")));
                c.push(format!("{{{}}}", v.join(",")));
            }
            Field::Struct(inner) => {
                let (ci, pi) = struct_value(r, structs, inner);
                p.push(format!("f{i}: {pi}"));
                c.push(ci);
            }
        }
    }
    (
        format!("{{{}}}", c.join(",")),
        format!("s{s} {{ {} }}", p.join(", ")),
    )
}

/// The scalar parts of a value of struct `s` named `prefix`, with their types.
fn leaves(structs: &[Vec<Field>], s: usize, prefix: &str, out: &mut Vec<(String, usize)>) {
    for (i, field) in structs[s].iter().enumerate() {
        match *field {
            Field::Scalar(t) => out.push((format!("{prefix}.f{i}"), t)),
            Field::Array(t, n) => {
                out.extend((0..n).map(|k| (format!("{prefix}.f{i}[{k}]"), t)));
            }
            Field::Struct(inner) => leaves(structs, inner, &format!("{prefix}.f{i}"), out),
        }
    }
}

/// The C library, the C caller (which includes the library) and the Pelago caller.
fn generate(seed: u64) -> (String, String, String) {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut structs: Vec<Vec<Field>> = Vec::new();
    for s in 0..STRUCTS {
        // Structs of one kind of field are the ones the calling conventions treat specially.
        let pools: [&[usize]; 5] = [
            &[0, 1, 2, 3, 4, 5, 6, 7, 8],
            &[7],
            &[8],
            &[7, 2],
            &[0, 4, 1],
        ];
        let pool = pools[r.below(5) as usize];
        let fields = (0..1 + r.below(5))
            .map(|_| {
                let t = pool[r.below(pool.len() as u64) as usize];
                match r.below(8) {
                    0 if s > 0 => Field::Struct(r.below(s) as usize),
                    1 | 2 => Field::Array(t, 1 + r.below(3)),
                    _ => Field::Scalar(t),
                }
            })
            .collect();
        structs.push(fields);
    }

    let mut lib = String::from("#include <stdint.h>\n");
    let mut pel = String::new();
    for (s, fields) in structs.iter().enumerate() {
        lib.push_str("typedef struct {");
        let _ = writeln!(pel, "@c struct s{s} {{");
        for (i, field) in fields.iter().enumerate() {
            match *field {
                Field::Scalar(t) => {
                    let _ = write!(lib, " {} f{i};", SCALARS[t].1);
                    let _ = writeln!(pel, "    f{i}: {}", SCALARS[t].0);
                }
                Field::Array(t, n) => {
                    let _ = write!(lib, " {} f{i}[{n}];", SCALARS[t].1);
                    let _ = writeln!(pel, "    f{i}: [{}; {n}]", SCALARS[t].0);
                }
                Field::Struct(inner) => {
                    let _ = write!(lib, " s{inner} f{i};");
                    let _ = writeln!(pel, "    f{i}: s{inner}");
                }
            }
        }
        let _ = writeln!(lib, " }} s{s};");
        pel.push_str("}\n");
    }

    let mut c_main = String::new();
    let mut p_main = String::new();
    let mut p_calls = String::new();
    for f in 0..FUNCTIONS {
        let params: Vec<Param> = (0..1 + r.below(13))
            .map(|_| {
                if r.below(5) < 2 {
                    Param::Struct(r.below(STRUCTS) as usize)
                } else {
                    Param::Scalar(r.below(SCALARS.len() as u64) as usize)
                }
            })
            .collect();
        let ret = r.below(STRUCTS) as usize;

        let mut c_params = Vec::new();
        let mut p_params = Vec::new();
        let mut read = Vec::new();
        for (i, param) in params.iter().enumerate() {
            match *param {
                Param::Scalar(t) => {
                    c_params.push(format!("{} a{i}", SCALARS[t].1));
                    p_params.push(format!("a{i}: {}", SCALARS[t].0));
                    read.push((format!("a{i}"), t));
                }
                Param::Struct(s) => {
                    c_params.push(format!("s{s} a{i}"));
                    p_params.push(format!("a{i}: s{s}"));
                    leaves(&structs, s, &format!("a{i}"), &mut read);
                }
            }
        }
        // `h` weighs every part by its place, so a part that arrives elsewhere changes the sum.
        let sum: String = read
            .iter()
            .enumerate()
            .map(|(w, (name, _))| format!(" h = h * 1.000001 + (double){name} * {};", w + 1))
            .collect();
        let _ = writeln!(
            lib,
            "double h{f}({}) {{ double h = 0;{sum} return h; }}",
            c_params.join(", ")
        );
        let (c_ret, _) = struct_value(&mut r, &structs, ret);
        let _ = writeln!(
            lib,
            "s{ret} r{f}({}) {{ s{ret} v = {c_ret}; return v; }}",
            c_params.join(", ")
        );
        let _ = writeln!(
            pel,
            "@link(\"LIB\")\next \"C\" fn h{f}({0}) -> float64\n@link(\"LIB\")\next \"C\" fn r{f}({0}) -> s{ret}",
            p_params.join(", ")
        );

        let mut c_args = Vec::new();
        let mut p_args = Vec::new();
        for param in &params {
            match *param {
                Param::Scalar(t) => {
                    let v = scalar_value(&mut r, t);
                    c_args.push(v.clone());
                    p_args.push(v);
                }
                Param::Struct(s) => {
                    let (c, p) = struct_value(&mut r, &structs, s);
                    c_args.push(format!("(s{s}){c}"));
                    p_args.push(p);
                }
            }
        }
        let (c_args, p_args) = (c_args.join(", "), p_args.join(", "));
        // Every number is a multiple of a quarter, or a sum printed in quarters, so integers compare.
        let _ = writeln!(
            c_main,
            "    printf(\"%lld\\n\", (long long)(h{f}({c_args}) * 4));"
        );
        let _ = writeln!(c_main, "    {{ s{ret} v = r{f}({c_args});");
        // A function for each call: one long `main` takes the optimiser far longer.
        let _ = writeln!(p_calls, "fn call{f}() {{");
        let _ = writeln!(p_main, "    call{f}()");
        let _ = writeln!(
            p_calls,
            "    print(((unsafe {{ h{f}({p_args}) }}) * 4.0).truncInt())"
        );
        let _ = writeln!(p_calls, "    const v{f} = unsafe {{ r{f}({p_args}) }}");
        let mut parts = Vec::new();
        leaves(&structs, ret, "", &mut parts);
        for (part, t) in parts {
            let _ = writeln!(
                c_main,
                "    printf(\"%lld\\n\", (long long)((double)v{part} * 4));"
            );
            let wide = if SCALARS[t].0 == "float64" {
                format!("v{f}{part}")
            } else {
                format!("(v{f}{part} to float64)")
            };
            let _ = writeln!(p_calls, "    print(({wide} * 4.0).truncInt())");
        }
        c_main.push_str("    }\n");
        p_calls.push_str("}\n");
    }
    let caller = format!("#include <stdio.h>\n{lib}int main(void) {{\n{c_main}    return 0;\n}}\n");
    let _ = write!(pel, "{p_calls}fn main() {{\n{p_main}}}\n");
    (lib, caller, pel)
}

fn run(command: &mut Command) -> Result<String, String> {
    let out = command.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "{}\n{}{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Builds the library with `cc` and the program for the matching target, and runs it.
fn pelago_side(dir: &Path, cc: &str, arch: &[&str], runner: &[&str]) -> Result<String, String> {
    let lib = dir.join(format!("lib-{cc}.so"));
    run(Command::new(cc)
        .args(["-shared", "-fPIC", "-O1", "-w", "-o"])
        .arg(&lib)
        .arg(dir.join("lib.c")))?;
    let source = std::fs::read_to_string(dir.join("main.pel")).map_err(|e| e.to_string())?;
    let file = dir.join(format!("main-{cc}.pel"));
    std::fs::write(&file, source.replace("LIB", &lib.to_string_lossy()))
        .map_err(|e| e.to_string())?;
    let program = dir.join(format!("program-{cc}"));
    run(Command::new(env!("CARGO_BIN_EXE_pelago"))
        .arg("build")
        .args(arch)
        .arg("-o")
        .arg(&program)
        .arg(&file))?;
    let mut command = match runner.split_first() {
        Some((first, rest)) => {
            let mut c = Command::new(first);
            c.args(rest).arg(&program);
            c
        }
        None => Command::new(&program),
    };
    run(&mut command)
}

#[test]
fn structs_and_arguments_cross_to_c_as_c_passes_them() {
    let number = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let count = number("PELAGO_FUZZ_FFI").unwrap_or(3);
    let first = number("PELAGO_FUZZ_SEED").unwrap_or(1);
    if run(Command::new("cc").arg("--version")).is_err() {
        assert!(std::env::var_os("CI").is_none(), "no C compiler");
        return;
    }
    let dir = std::env::temp_dir().join(format!("pelago-fuzz-ffi-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for seed in first..first + count {
        let (lib, caller, pel) = generate(seed);
        for (name, text) in [("lib.c", &lib), ("caller.c", &caller), ("main.pel", &pel)] {
            std::fs::write(dir.join(name), text).unwrap();
        }
        let reference = dir.join("reference");
        run(Command::new("cc")
            .args(["-O1", "-w", "-o"])
            .arg(&reference)
            .arg(dir.join("caller.c")))
        .unwrap_or_else(|e| panic!("seed {seed}: the C caller: {e}"));
        let want = run(&mut Command::new(&reference)).unwrap();
        let mut targets: Vec<(&str, &[&str], &[&str])> = vec![("cc", &[], &[])];
        if std::env::var_os("PELAGO_FUZZ_ARM").is_some() {
            targets.push((
                "aarch64-linux-gnu-gcc",
                &["--arch=aarch64"],
                &["qemu-aarch64", "-L", "/usr/aarch64-linux-gnu"],
            ));
        }
        for (cc, arch, runner) in targets {
            let got = pelago_side(&dir, cc, arch, runner)
                .unwrap_or_else(|e| panic!("seed {seed}, {cc}: {e}\nsources in {}", dir.display()));
            assert!(
                got == want,
                "seed {seed}, {cc}: the output differs from C's; sources in {}",
                dir.display()
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}
