//! A loop must never read what its body has freed: every way of changing every kind of container
//! inside a loop over it is either refused by the checker or runs without a use after free.

use std::process::Command;

#[test]
fn accepted_loops_never_free_what_they_walk() {
    // The declaration, what is walked, and the changes to try.
    let list = [
        "xs.push!(\"z\" + \"z\")",
        "xs.clear!()",
        "xs.pop!()",
        "xs.remove!(0)",
        "xs.insert!(0, \"z\" + \"z\")",
        "xs = [\"z\" + \"z\"]",
        "xs[0] = \"z\" + \"z\"",
        "xs.sort!()",
        "grow(xs!)",
        "change(1)",
        "for y of xs { xs.push!(copy y) }",
        "{ const moved = sink xs }",
    ];
    let cases: [(&str, &str, &[&str]); 5] = [
        (
            "var xs = [\"a\" + \"1\", \"b\" + \"2\"]\n    const change = [inout xs] i ~> xs.push!(\"z\" + \"z\")",
            "xs",
            &list,
        ),
        (
            "var xs = [\"a\" + \"1\", \"b\" + \"2\"]\n    const change = [inout xs] i ~> xs.clear!()",
            "xs[0..2]",
            &list,
        ),
        (
            "var m: map<string, string> = {:}\n    m.insert!(\"k\" + \"1\", \"v\" + \"1\")",
            "m",
            &[
                "for i in 0..40 { m.insert!(\"n#i\", \"w\") }",
                "m = {:}",
                "m.clear!()",
            ],
        ),
        (
            "var s = \"abc\" + \"def\"",
            "s.chars()",
            &["s += \"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"", "s = \"z\" + \"z\""],
        ),
        (
            "var g = [[\"a\" + \"1\", \"b\" + \"2\"]]",
            "g[0]",
            &["g.clear!()", "g[0].push!(\"z\" + \"z\")", "g[0] = []"],
        ),
    ];
    let dir = std::env::temp_dir().join(format!("pelago-walk-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("walk.pel");
    let mut bad = Vec::new();
    for (decl, over, changes) in cases {
        for change in changes {
            let src = format!(
                "fn grow(xs!: [string]) {{ for i in 0..20 {{ xs.push!(\"z#i\") }} }}\n\n\
                 fn main() {{\n    {decl}\n    var turns = 0\n    for x of {over} {{\n        {change}\n        \
                 print(x)\n        turns += 1\n        if turns > 3 {{ break }}\n    }}\n}}\n"
            );
            std::fs::write(&path, &src).unwrap();
            let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
                .args(["run", "--interp"])
                .arg(&path)
                .output()
                .expect("pelago starts");
            let err = String::from_utf8_lossy(&out.stderr);
            if err.contains("after it was freed") || err.contains("panicked") {
                bad.push(format!("{err}\n{src}"));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        bad.is_empty(),
        "{} programs:\n{}",
        bad.len(),
        bad.join("\n")
    );
}
