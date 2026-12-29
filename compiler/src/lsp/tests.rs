use super::json::{obj, text, Json};
use super::*;

const SRC: &str = "fn add(a: int, b: int) -> int { a + b }\nfn main() {\n    const x = add(1, 2)\n    print(x)\n}\n";
const URI: &str = "file:///work/demo.pel";

fn pos(line: i64, ch: i64) -> Json {
    obj(vec![
        ("line", Json::Num(line as f64)),
        ("character", Json::Num(ch as f64)),
    ])
}

fn request(id: i64, method: &str, params: Json) -> Json {
    obj(vec![
        ("jsonrpc", text("2.0")),
        ("id", Json::Num(id as f64)),
        ("method", text(method)),
        ("params", params),
    ])
}

fn note(method: &str, params: Json) -> Json {
    obj(vec![
        ("jsonrpc", text("2.0")),
        ("method", text(method)),
        ("params", params),
    ])
}

fn doc(uri: &str) -> Json {
    obj(vec![("uri", text(uri))])
}

fn open(s: &mut Server, uri: &str, src: &str) -> Vec<Json> {
    s.handle(&note(
        "textDocument/didOpen",
        obj(vec![(
            "textDocument",
            obj(vec![("uri", text(uri)), ("text", text(src))]),
        )]),
    ))
}

fn at(uri: &str, line: i64, ch: i64) -> Json {
    obj(vec![
        ("textDocument", doc(uri)),
        ("position", pos(line, ch)),
    ])
}

fn result(r: Vec<Json>) -> Json {
    r.into_iter()
        .next()
        .and_then(|m| m.get("result").cloned())
        .expect("a result")
}

fn diagnostics(msgs: &[Json]) -> Vec<(String, Vec<String>)> {
    msgs.iter()
        .filter(|m| m.get("method").and_then(Json::str) == Some("textDocument/publishDiagnostics"))
        .map(|m| {
            let p = m.get("params").unwrap();
            let msgs = p
                .get("diagnostics")
                .and_then(Json::arr)
                .unwrap()
                .iter()
                .map(|d| d.get("message").and_then(Json::str).unwrap().to_string())
                .collect();
            (p.get("uri").and_then(Json::str).unwrap().to_string(), msgs)
        })
        .collect()
}

fn started() -> Server {
    let mut s = Server::new();
    let r = s.handle(&request(
        1,
        "initialize",
        obj(vec![("rootUri", Json::Null)]),
    ));
    let caps = result(r);
    assert_eq!(
        caps.get("capabilities")
            .and_then(|c| c.get("hoverProvider")),
        Some(&Json::Bool(true))
    );
    s
}

#[test]
fn json_round_trip_and_errors() {
    let src = r#"{"a":[1,2.5,-3e2,true,null,"x\n\"y\u00e9\ud83d\ude00"],"b":{}}"#;
    let v = Json::parse(src).unwrap();
    assert_eq!(Json::parse(&v.dump()).unwrap(), v);
    assert_eq!(
        v.get("a").and_then(Json::arr).unwrap()[5].str(),
        Some("x\n\"y\u{e9}\u{1F600}")
    );
    for bad in [
        "",
        "{",
        "[1,]",
        "{\"a\" 1}",
        "\"abc",
        "tru",
        "[1] x",
        "\"\\q\"",
    ] {
        assert!(Json::parse(bad).is_err(), "{bad}");
    }
    // Deep nesting is refused, not a stack overflow.
    assert!(Json::parse(&"[".repeat(10_000)).is_err());
}

#[test]
fn json_reader_survives_random_input() {
    let mut x: u64 = 0x2545F4914F6CDD1D;
    let alphabet = b"{}[]\":,0123456789.-+eE tfnrul\\ua";
    for _ in 0..3000 {
        let mut s = String::new();
        for _ in 0..(x % 40) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            s.push(alphabet[(x % alphabet.len() as u64) as usize] as char);
        }
        let _ = Json::parse(&s);
    }
}

#[test]
fn frames_are_read_and_written() {
    let mut buf: Vec<u8> = Vec::new();
    write_frame(&mut buf, &obj(vec![("a", text("é"))])).unwrap();
    let mut two = buf.clone();
    two.extend_from_slice(&buf);
    let mut input = std::io::Cursor::new(two);
    let first = read_frame(&mut input).unwrap();
    assert_eq!(first, "{\"a\":\"é\"}");
    assert!(read_frame(&mut input).is_some());
    assert!(read_frame(&mut input).is_none());
}

#[test]
fn positions_count_utf16_units() {
    let src = "a😀b\nxy";
    let m = LineMap::new(src);
    assert_eq!(m.position(0), (0, 0));
    assert_eq!(m.position(1), (0, 1));
    assert_eq!(m.position(5), (0, 3)); // after the emoji: two UTF-16 units
    assert_eq!(m.position(6), (0, 4)); // after `b`
    assert_eq!(m.position(src.len()), (1, 2));
    assert_eq!(m.offset(0, 3), 5);
    assert_eq!(m.offset(1, 1), 8);
    assert_eq!(m.offset(9, 0), src.len());
    for off in 0..=src.len() {
        if src.is_char_boundary(off) {
            let (l, c) = m.position(off);
            assert_eq!(m.offset(l, c), off);
        }
    }
}

#[test]
fn diagnostics_come_and_go() {
    let mut s = started();
    let bad = "fn main() {\n    const x: int = \"no\"\n}\n";
    let d = diagnostics(&open(&mut s, URI, bad));
    assert_eq!(d.len(), 1);
    assert!(!d[0].1.is_empty(), "{d:?}");
    // Fixing the file clears them.
    let fixed = s.handle(&note(
        "textDocument/didChange",
        obj(vec![
            ("textDocument", doc(URI)),
            (
                "contentChanges",
                Json::Arr(vec![obj(vec![("text", text(SRC))])]),
            ),
        ]),
    ));
    let d = diagnostics(&fixed);
    assert_eq!(d, vec![(URI.to_string(), vec![])]);
}

#[test]
fn syntax_errors_are_reported() {
    let mut s = started();
    let d = diagnostics(&open(&mut s, URI, "fn main() {\n    const = \n}\n"));
    assert!(d.iter().any(|(_, m)| !m.is_empty()), "{d:?}");
}

#[test]
fn a_diagnostic_links_to_the_page_of_its_code() {
    let mut s = started();
    let out = open(&mut s, URI, "fn main() {\n    const x: int = \"no\"\n}\n");
    let sent: String = out.iter().map(Json::dump).collect();
    assert!(sent.contains("E0301"), "{sent}");
    assert!(sent.contains("/docs/reference/errors/E0301"), "{sent}");
}

#[test]
fn hover_definition_references() {
    let mut s = started();
    open(&mut s, URI, SRC);
    // Hover on `add` in the call (line 2, column 14).
    let h = result(s.handle(&request(2, "textDocument/hover", at(URI, 2, 14))));
    let value = h
        .get("contents")
        .and_then(|c| c.get("value"))
        .and_then(Json::str)
        .unwrap();
    assert!(value.contains("fn add(a: int, b: int) -> int"), "{value}");
    // Hover on the local `x` in `print(x)`.
    let h = result(s.handle(&request(3, "textDocument/hover", at(URI, 3, 10))));
    let value = h
        .get("contents")
        .and_then(|c| c.get("value"))
        .and_then(Json::str)
        .unwrap();
    assert!(value.contains("(local) x: int"), "{value}");
    // Hover on a literal gives its type.
    let h = result(s.handle(&request(4, "textDocument/hover", at(URI, 2, 18))));
    assert!(h
        .get("contents")
        .and_then(|c| c.get("value"))
        .and_then(Json::str)
        .unwrap()
        .contains("int"));
    // Go to definition of `add`.
    let d = result(s.handle(&request(5, "textDocument/definition", at(URI, 2, 14))));
    assert_eq!(d.get("uri").and_then(Json::str), Some(URI));
    let start = d.get("range").and_then(|r| r.get("start")).unwrap();
    assert_eq!(start.get("line").and_then(Json::int), Some(0));
    assert_eq!(start.get("character").and_then(Json::int), Some(3));
    // References to `add`: the declaration and the call.
    let mut params = at(URI, 2, 14);
    if let Json::Obj(f) = &mut params {
        f.push((
            "context".to_string(),
            obj(vec![("includeDeclaration", Json::Bool(true))]),
        ));
    }
    let r = result(s.handle(&request(6, "textDocument/references", params)));
    assert_eq!(r.arr().unwrap().len(), 2, "{r:?}");
    // Nothing to say about whitespace.
    let r = s.handle(&request(7, "textDocument/definition", at(URI, 1, 1)));
    assert_eq!(r[0].get("result"), Some(&Json::Null));
}

#[test]
fn outline_lists_declarations_with_members() {
    let mut s = started();
    let src = "struct point {\n    x: float\n    y: float\n    fn len(self) -> float = self.x\n}\nenum shape { circle(float), empty }\nfn main() { }\n";
    open(&mut s, URI, src);
    let r = result(s.handle(&request(
        2,
        "textDocument/documentSymbol",
        obj(vec![("textDocument", doc(URI))]),
    )));
    let names: Vec<&str> = r
        .arr()
        .unwrap()
        .iter()
        .map(|s| s.get("name").and_then(Json::str).unwrap())
        .collect();
    assert_eq!(names, ["point", "shape", "main"]);
    let kids: Vec<&str> = r.arr().unwrap()[0]
        .get("children")
        .and_then(Json::arr)
        .unwrap()
        .iter()
        .map(|s| s.get("name").and_then(Json::str).unwrap())
        .collect();
    assert_eq!(kids, ["x", "y", "len"]);
}

#[test]
fn semantic_tokens_are_ordered_and_cover_names() {
    let mut s = started();
    open(&mut s, URI, SRC);
    let r = result(s.handle(&request(
        2,
        "textDocument/semanticTokens/full",
        obj(vec![("textDocument", doc(URI))]),
    )));
    let data: Vec<i64> = r
        .get("data")
        .and_then(Json::arr)
        .unwrap()
        .iter()
        .map(|n| n.int().unwrap())
        .collect();
    assert!(!data.is_empty() && data.len().is_multiple_of(5));
    // Rebuild absolute positions: they never go backwards.
    let (mut line, mut col) = (0i64, 0i64);
    let mut types = Vec::new();
    for t in data.chunks(5) {
        line += t[0];
        col = if t[0] == 0 { col + t[1] } else { t[1] };
        assert!(t[2] > 0);
        types.push((line, col, TOKEN_TYPES[t[3] as usize]));
    }
    // `add` in the call is a function, `x` in `print(x)` a variable, `int` a type.
    assert!(types.contains(&(2, 14, "function")), "{types:?}");
    assert!(types.contains(&(3, 10, "variable")), "{types:?}");
    assert!(types.contains(&(0, 10, "parameter")) || types.contains(&(0, 7, "parameter")));
}

#[test]
fn semantic_tokens_say_which_kind_of_keyword() {
    let mut s = started();
    open(
        &mut s,
        URI,
        "fn main() {\n    var n = 0\n    if true {\n        n = 1\n    }\n}\n",
    );
    let r = result(s.handle(&request(
        2,
        "textDocument/semanticTokens/full",
        obj(vec![("textDocument", doc(URI))]),
    )));
    let data: Vec<i64> = r
        .get("data")
        .and_then(Json::arr)
        .unwrap()
        .iter()
        .map(|n| n.int().unwrap())
        .collect();
    let (mut line, mut col) = (0i64, 0i64);
    let mut keywords = Vec::new();
    for t in data.chunks(5) {
        line += t[0];
        col = if t[0] == 0 { col + t[1] } else { t[1] };
        if TOKEN_TYPES[t[3] as usize] == "keyword" {
            let mods: Vec<&str> = TOKEN_MODIFIERS
                .iter()
                .enumerate()
                .filter(|(i, _)| t[4] & (1 << i) != 0)
                .map(|(_, m)| *m)
                .collect();
            keywords.push((line, col, mods));
        }
    }
    // `fn` declares, `var` binds, `if` controls the flow, `true` is a constant.
    assert!(keywords.contains(&(0, 0, vec![])), "{keywords:?}");
    assert!(keywords.contains(&(1, 4, vec!["binding"])), "{keywords:?}");
    assert!(keywords.contains(&(2, 4, vec!["control"])), "{keywords:?}");
    assert!(keywords.contains(&(2, 7, vec!["constant"])), "{keywords:?}");
}

#[test]
fn a_workspace_package_sees_other_files() {
    let dir = std::env::temp_dir().join(format!("pelago-lsp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("util.pel"),
        "pub fn twice(x: int) -> int = x * 2\n",
    )
    .unwrap();
    let main_src = "import { twice } = .util\nfn main() {\n    print(twice(4))\n}\n";
    std::fs::write(dir.join("main.pel"), main_src).unwrap();
    let root = path_to_uri(&dir);
    let mut s = Server::new();
    s.handle(&request(
        1,
        "initialize",
        obj(vec![("rootUri", text(root.clone()))]),
    ));
    let main_uri = format!("{root}/main.pel");
    let d = diagnostics(&open(&mut s, &main_uri, main_src));
    assert!(d.iter().all(|(_, m)| m.is_empty()), "{d:?}");
    // `twice` is defined in the other file.
    let r = result(s.handle(&request(2, "textDocument/definition", at(&main_uri, 2, 10))));
    assert_eq!(
        r.get("uri").and_then(Json::str),
        Some(format!("{root}/util.pel").as_str())
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn definition_reaches_library_and_modules() {
    let mut s = started();
    let src = "const m = max(1, 2)\nconst t = \"a\".replace(\"a\", \"b\")\n";
    open(&mut s, URI, src);
    // `max` is declared in the library: the answer is a readable file that holds it.
    let r = result(s.handle(&request(2, "textDocument/definition", at(URI, 0, 11))));
    let uri = r.get("uri").and_then(Json::str).expect("a uri").to_string();
    assert!(uri.ends_with("/core/core/math.pel"), "{uri}");
    let path = uri_to_path(&uri).expect("a path");
    let file = std::fs::read_to_string(path).expect("the library file");
    assert!(file.contains("fn max"));
    // A method of a library type.
    let r = result(s.handle(&request(3, "textDocument/definition", at(URI, 1, 17))));
    let uri = r.get("uri").and_then(Json::str).expect("a uri");
    assert!(uri.ends_with("/core/core/strings.pel"), "{uri}");
}

#[test]
fn unknown_requests_get_an_error_and_exit_works() {
    let mut s = started();
    let r = s.handle(&request(9, "workspace/whatever", Json::Null));
    assert_eq!(
        r[0].get("error")
            .and_then(|e| e.get("code"))
            .and_then(Json::int),
        Some(-32601)
    );
    s.handle(&request(10, "shutdown", Json::Null));
    s.handle(&note("exit", Json::Null));
    assert!(s.exited);
}

#[test]
fn the_server_survives_every_example() {
    for (i, src) in [
        include_str!("../../../examples/tour.pel"),
        include_str!("../../../examples/programs/shapes.pel"),
        include_str!("../../../examples/programs/words.pel"),
    ]
    .iter()
    .enumerate()
    {
        let mut s = started();
        let uri = format!("file:///work/ex{i}.pel");
        open(&mut s, &uri, src);
        // Ask about every position of the first lines: nothing may crash.
        for line in 0..40 {
            for col in [0, 3, 7, 12] {
                s.handle(&request(2, "textDocument/hover", at(&uri, line, col)));
                s.handle(&request(3, "textDocument/definition", at(&uri, line, col)));
            }
        }
        s.handle(&request(
            4,
            "textDocument/semanticTokens/full",
            obj(vec![("textDocument", doc(&uri))]),
        ));
    }
}

#[test]
fn completion_offers_members_after_a_dot_and_names_elsewhere() {
    let mut s = started();
    let src = "struct point {\n    x: float\n    y: float\n    fn len(self) -> float = self.x\n}\nfn main() {\n    const p = point { x: 1.0, y: 2.0 }\n    const total = 1\n    p.\n}\n";
    open(&mut s, URI, src);
    let labels = |r: Json| -> Vec<String> {
        r.arr()
            .unwrap()
            .iter()
            .map(|i| i.get("label").and_then(Json::str).unwrap().to_string())
            .collect()
    };
    // After `p.` (line 8, column 6): the members of `point`.
    let after_dot = labels(result(s.handle(&request(
        2,
        "textDocument/completion",
        at(URI, 8, 6),
    ))));
    assert!(
        after_dot.contains(&"x".to_string()) && after_dot.contains(&"len".to_string()),
        "{after_dot:?}"
    );
    // On a fresh line: keywords, declarations and the locals so far.
    let names = labels(result(s.handle(&request(
        3,
        "textDocument/completion",
        at(URI, 8, 4),
    ))));
    for want in ["fn", "point", "main", "p", "total", "print"] {
        assert!(names.contains(&want.to_string()), "{want}: {names:?}");
    }
}

fn code_actions(
    s: &mut Server,
    uri: &str,
    line: i64,
    from: i64,
    to: i64,
) -> Vec<(String, String, String)> {
    let params = obj(vec![
        ("textDocument", doc(uri)),
        (
            "range",
            obj(vec![("start", pos(line, from)), ("end", pos(line, to))]),
        ),
        ("context", obj(vec![("diagnostics", Json::Arr(vec![]))])),
    ]);
    let r = result(s.handle(&request(9, "textDocument/codeAction", params)));
    r.arr()
        .unwrap()
        .iter()
        .map(|a| {
            let e = &a
                .get("edit")
                .unwrap()
                .get("changes")
                .unwrap()
                .get(uri)
                .unwrap()
                .arr()
                .unwrap()[0];
            let r = e.get("range").unwrap();
            let p = |k: &str| {
                let p = r.get(k).unwrap();
                format!(
                    "{}:{}",
                    p.get("line").unwrap().int().unwrap(),
                    p.get("character").unwrap().int().unwrap()
                )
            };
            (
                a.get("title").and_then(Json::str).unwrap().to_string(),
                format!("{}-{}", p("start"), p("end")),
                e.get("newText").and_then(Json::str).unwrap().to_string(),
            )
        })
        .collect()
}

#[test]
fn completion_after_a_dot_on_built_in_types_lists_only_their_methods() {
    let labels = |src: &str, line: i64, ch: i64| -> Vec<String> {
        let mut s = started();
        open(&mut s, URI, src);
        let r = result(s.handle(&request(2, "textDocument/completion", at(URI, line, ch))));
        let items = r.arr().or_else(|| r.get("items").and_then(Json::arr));
        items
            .unwrap_or(&[])
            .iter()
            .filter_map(|i| i.get("label").and_then(Json::str).map(str::to_string))
            .collect()
    };
    let list = labels("fn main() {\n    var xs = [1]\n    xs.\n}\n", 2, 7);
    assert!(list.contains(&"push".to_string()) && list.contains(&"len".to_string()));
    assert!(!list.contains(&"trim".to_string()), "{list:?}");
    let text = labels("fn main() {\n    const s = \"a\"\n    s.\n}\n", 2, 6);
    assert!(text.contains(&"trim".to_string()) && !text.contains(&"push".to_string()));
    assert!(text.len() < 80, "{}", text.len());
}

#[test]
fn code_action_changes_a_misspelt_name_to_the_suggestion() {
    let mut s = started();
    let src = "fn total() -> int { 1 }\nfn main() {\n    const x = totl()\n    print(x)\n}\n";
    open(&mut s, URI, src);
    let acts = code_actions(&mut s, URI, 2, 14, 14);
    assert_eq!(
        acts,
        vec![(
            "Change to `total`".into(),
            "2:14-2:18".into(),
            "total".into()
        )]
    );
    // Nothing is offered away from the problem.
    assert!(code_actions(&mut s, URI, 0, 0, 0).is_empty());
}

#[test]
fn code_action_removes_unused_imports() {
    let mut s = started();
    let src = "import { print_line, other } = std.io\nimport std.fmt\nfn main() {\n    print_line(\"hi\")\n}\n";
    let out = open(&mut s, URI, src);
    // Unused imports show up as hints, without making the file fail to compile.
    let hints = out
        .iter()
        .flat_map(|m| {
            m.get("params")
                .and_then(|p| p.get("diagnostics"))
                .and_then(Json::arr)
                .unwrap_or(&[])
                .to_vec()
        })
        .filter(|d| d.get("code").and_then(Json::str) == Some("unused-import"))
        .count();
    assert_eq!(hints, 2);
    // The comma goes with the name.
    assert_eq!(
        code_actions(&mut s, URI, 0, 0, 40),
        vec![(
            "Remove unused import `other`".into(),
            "0:19-0:26".into(),
            String::new()
        )]
    );
    // A whole unused import takes its line.
    assert_eq!(
        code_actions(&mut s, URI, 1, 0, 20),
        vec![(
            "Remove unused import".into(),
            "1:0-2:0".into(),
            String::new()
        )]
    );
}

fn rename_params(uri: &str, line: i64, ch: i64, new: &str) -> Json {
    let mut p = at(uri, line, ch);
    if let Json::Obj(f) = &mut p {
        f.push(("newName".to_string(), text(new)));
    }
    p
}

#[test]
fn semantic_tokens_call_library_methods_methods() {
    let mut s = started();
    let src =
        "fn main() {\n    const xs = [1]\n    const n = xs.len()\n    const m = max(1, 2)\n}\n";
    open(&mut s, URI, src);
    let r = result(s.handle(&request(
        2,
        "textDocument/semanticTokens/full",
        obj(vec![("textDocument", doc(URI))]),
    )));
    let data: Vec<i64> = r
        .get("data")
        .and_then(Json::arr)
        .unwrap_or(&[])
        .iter()
        .filter_map(Json::int)
        .collect();
    let (mut line, mut col) = (0, 0);
    let mut kinds = Vec::new();
    for t in data.chunks(5) {
        line += t[0];
        col = if t[0] == 0 { col + t[1] } else { t[1] };
        let word =
            &src.lines().nth(line as usize).unwrap_or("")[col as usize..(col + t[2]) as usize];
        kinds.push((word.to_string(), TOKEN_TYPES[t[3] as usize]));
    }
    assert!(kinds.contains(&("len".to_string(), "method")), "{kinds:?}");
    assert!(
        kinds.contains(&("max".to_string(), "function")),
        "{kinds:?}"
    );
}

#[test]
fn rename_changes_declaration_and_uses() {
    let mut s = started();
    open(&mut s, URI, SRC);
    let r = result(s.handle(&request(
        2,
        "textDocument/rename",
        rename_params(URI, 2, 14, "plus"),
    )));
    let edits = r
        .get("changes")
        .and_then(|c| c.get(URI))
        .and_then(Json::arr)
        .unwrap();
    assert_eq!(edits.len(), 2, "{r:?}");
    assert!(edits
        .iter()
        .all(|e| e.get("newText").and_then(Json::str) == Some("plus")));
    // A local, a keyword and a library name are refused.
    let r = s.handle(&request(
        3,
        "textDocument/rename",
        rename_params(URI, 2, 14, "fn"),
    ));
    assert!(r[0].get("error").is_some(), "{r:?}");
    let r = s.handle(&request(4, "textDocument/prepareRename", at(URI, 3, 4)));
    assert_eq!(r[0].get("result"), Some(&Json::Null), "print is built in");
    let p = result(s.handle(&request(5, "textDocument/prepareRename", at(URI, 2, 10))));
    assert_eq!(p.get("placeholder").and_then(Json::str), Some("x"));
}

#[test]
fn rename_reaches_other_files_of_the_package() {
    let dir = std::env::temp_dir().join(format!("pelago-lsp-rename-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("util.pel"),
        "pub fn twice(x: int) -> int = x * 2\n",
    )
    .unwrap();
    let main_src = "import { twice } = .util\nfn main() {\n    print(twice(4))\n}\n";
    std::fs::write(dir.join("main.pel"), main_src).unwrap();
    let root = path_to_uri(&dir);
    let mut s = Server::new();
    s.handle(&request(
        1,
        "initialize",
        obj(vec![("rootUri", text(root.clone()))]),
    ));
    let main_uri = format!("{root}/main.pel");
    open(&mut s, &main_uri, main_src);
    let r = result(s.handle(&request(
        2,
        "textDocument/rename",
        rename_params(&main_uri, 2, 10, "double"),
    )));
    let changes = r.get("changes").unwrap();
    let util = changes.get(&format!("{root}/util.pel")).and_then(Json::arr);
    assert_eq!(util.map(|u| u.len()), Some(1), "{r:?}");
    assert!(changes.get(&main_uri).and_then(Json::arr).unwrap().len() >= 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn debounced_edits_show_syntax_errors_now_and_check_the_package_on_flush() {
    let mut s = started();
    s.debounce = true;
    let change = |s: &mut Server, text_: &str| {
        s.handle(&note(
            "textDocument/didChange",
            obj(vec![
                ("textDocument", doc(URI)),
                (
                    "contentChanges",
                    Json::Arr(vec![obj(vec![("text", text(text_))])]),
                ),
            ]),
        ))
    };
    // A type error waits for the check; nothing is published by the edit itself.
    let type_error = "fn main() {\n    const a: int = \"x\"\n}\n";
    assert!(change(&mut s, type_error).is_empty());
    assert!(s.has_pending());
    // A syntax error is shown at once.
    let d = diagnostics(&change(&mut s, "fn main( {\n"));
    assert!(d.iter().any(|(_, m)| !m.is_empty()), "{d:?}");
    // Two more edits, one check: the last text is what gets checked.
    change(&mut s, type_error);
    let d = diagnostics(&s.flush());
    assert!(
        d.iter().any(|(_, m)| m.iter().any(|x| x.contains("int"))),
        "{d:?}"
    );
    assert!(!s.has_pending());
    // Fixing the text clears the diagnostics on the next flush.
    change(&mut s, "fn main() {\n}\n");
    let d = diagnostics(&s.flush());
    assert!(d.iter().all(|(_, m)| m.is_empty()), "{d:?}");
}

#[test]
fn signature_help_marks_the_parameter_being_written() {
    let mut s = started();
    let src = "fn add(a: int, b: int) -> int { a + b }\nfn main() {\n    const x = add(1, )\n}\n";
    open(&mut s, URI, src);
    let help = |s: &mut Server, id, ch| {
        result(s.handle(&request(id, "textDocument/signatureHelp", at(URI, 2, ch))))
    };
    // After `add(` and after the comma.
    let h = help(&mut s, 2, 18);
    assert_eq!(h.get("activeParameter").and_then(Json::int), Some(0));
    let sig = &h.get("signatures").and_then(Json::arr).unwrap()[0];
    assert_eq!(
        sig.get("label").and_then(Json::str),
        Some("fn add(a: int, b: int) -> int")
    );
    assert_eq!(sig.get("parameters").and_then(Json::arr).unwrap().len(), 2);
    let h = help(&mut s, 3, 21);
    assert_eq!(h.get("activeParameter").and_then(Json::int), Some(1));
    // Outside a call there is nothing.
    let r = s.handle(&request(4, "textDocument/signatureHelp", at(URI, 2, 8)));
    assert_eq!(r[0].get("result"), Some(&Json::Null));
}

fn error_message(r: &[Json]) -> String {
    r[0].get("error")
        .and_then(|e| e.get("message"))
        .and_then(Json::str)
        .unwrap_or_default()
        .to_string()
}

#[test]
fn rename_refuses_a_clash_and_allows_a_free_name() {
    let mut s = started();
    let src = "fn add(a: int, b: int) -> int { a + b }\nfn plus(a: int) -> int { a }\nfn main() {\n    print(add(1, 2))\n}\n";
    open(&mut s, URI, src);
    let r = s.handle(&request(
        2,
        "textDocument/rename",
        rename_params(URI, 3, 10, "plus"),
    ));
    assert!(error_message(&r).contains("would cause"), "{r:?}");
    // Inside a function: a parameter cannot take the name of another one.
    let r = s.handle(&request(
        3,
        "textDocument/rename",
        rename_params(URI, 0, 7, "b"),
    ));
    assert!(error_message(&r).contains("would cause"), "{r:?}");
    let r = s.handle(&request(
        4,
        "textDocument/rename",
        rename_params(URI, 0, 7, "left"),
    ));
    assert!(
        r[0].get("result").is_some_and(|v| *v != Json::Null),
        "{r:?}"
    );
}

#[test]
fn rename_follows_fields_methods_and_cases() {
    let mut s = started();
    let src = "struct point {\n    x: float\n    y: float\n    fn len(self) -> float = self.x\n}\nenum shape { circle(float), empty }\nfn main() {\n    const p = point { x: 1.0, y: 2.0 }\n    const q = p.x\n    print(q + p.len())\n    switch p {\n        case point { x: 1.0, y: _ }: print(1)\n        default: print(2)\n    }\n}\n";
    let uri = "file:///work/members.pel";
    let d = diagnostics(&open(&mut s, uri, src));
    assert!(d.iter().all(|(_, m)| m.is_empty()), "{d:?}");
    // `x`: the declaration, `self.x`, the literal, `p.x` and the pattern.
    let r = result(s.handle(&request(
        2,
        "textDocument/rename",
        rename_params(uri, 1, 4, "px"),
    )));
    let edits = r
        .get("changes")
        .and_then(|c| c.get(uri))
        .and_then(Json::arr)
        .unwrap();
    assert_eq!(edits.len(), 5, "{r:?}");
    // The method, from its call.
    let r = result(s.handle(&request(
        3,
        "textDocument/rename",
        rename_params(uri, 9, 18, "norm"),
    )));
    let edits = r
        .get("changes")
        .and_then(|c| c.get(uri))
        .and_then(Json::arr)
        .unwrap();
    assert_eq!(edits.len(), 2, "{r:?}");
    // A field name cannot take another field's name.
    let r = s.handle(&request(
        4,
        "textDocument/rename",
        rename_params(uri, 1, 4, "y"),
    ));
    assert!(error_message(&r).contains("would cause"), "{r:?}");
}

#[test]
fn formatting_replaces_the_document_or_returns_nothing() {
    let mut s = started();
    open(&mut s, URI, "fn main() {\n  print(1)   \n}\n");
    let params = obj(vec![("textDocument", doc(URI))]);
    let r = result(s.handle(&request(5, "textDocument/formatting", params.clone())));
    let edits = r.arr().unwrap();
    assert_eq!(edits.len(), 1);
    assert_eq!(
        edits[0].get("newText").and_then(Json::str),
        Some("fn main() {\n    print(1)\n}\n")
    );
    open(&mut s, URI, "fn main() {\n    print(1)\n}\n");
    let r = result(s.handle(&request(6, "textDocument/formatting", params)));
    assert!(r.arr().unwrap().is_empty());
}

#[test]
fn hover_shows_field_types_and_signature_help_handles_bang_calls() {
    let mut s = started();
    let src = "struct p {\n    x: int\n}\nfn main() {\n    var xs = [1]\n    xs.push!(2)\n    const q = p { x: 1 }\n    const y = q.x\n}\n";
    open(&mut s, URI, src);
    let r = result(s.handle(&request(2, "textDocument/hover", at(URI, 7, 17))));
    let v = r
        .get("contents")
        .and_then(|c| c.get("value"))
        .and_then(Json::str);
    assert!(v.is_some_and(|v| v.contains("(field) x: int")), "{v:?}");
    let r = result(s.handle(&request(3, "textDocument/signatureHelp", at(URI, 5, 13))));
    let label = r
        .get("signatures")
        .and_then(Json::arr)
        .and_then(|a| a.first())
        .and_then(|x| x.get("label"))
        .and_then(Json::str);
    assert!(label.is_some_and(|l| l.contains("push")), "{label:?}");
}

#[test]
fn a_text_checked_before_is_not_checked_again() {
    let mut s = started();
    open(&mut s, URI, SRC);
    let first = s.analysis_for(URI).unwrap();
    // Same text, asked again: the same check.
    assert!(Rc::ptr_eq(&first, &s.analysis_for(URI).unwrap()));
    // An edit that breaks the file is a new check with the new error ...
    let broken = SRC.replace("a + b", "a + c");
    s.handle(&note(
        "textDocument/didChange",
        obj(vec![
            ("textDocument", doc(URI)),
            (
                "contentChanges",
                Json::Arr(vec![obj(vec![("text", text(&broken))])]),
            ),
        ]),
    ));
    let second = s.analysis_for(URI).unwrap();
    assert!(!Rc::ptr_eq(&first, &second));
    assert!(!second.diags.is_empty());
    // ... and undoing it finds the first check again, with no errors.
    s.handle(&note(
        "textDocument/didChange",
        obj(vec![
            ("textDocument", doc(URI)),
            (
                "contentChanges",
                Json::Arr(vec![obj(vec![("text", text(SRC))])]),
            ),
        ]),
    ));
    let third = s.analysis_for(URI).unwrap();
    assert!(Rc::ptr_eq(&first, &third));
    assert!(third.diags.is_empty());
}

#[test]
fn the_workspace_walk_skips_tool_folders_and_reads_the_disk_once_per_edit() {
    let dir = std::env::temp_dir().join(format!("pelago-lsp-walk-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for sub in ["node_modules/dep", ".git/hooks"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
        std::fs::write(dir.join(sub).join("broken.pel"), "fn (((\n").unwrap();
    }
    let main_src = "fn main() {\n    print(1)\n}\n";
    std::fs::write(dir.join("main.pel"), main_src).unwrap();
    let root = path_to_uri(&dir);
    let mut s = Server::new();
    s.handle(&request(
        1,
        "initialize",
        obj(vec![("rootUri", text(root.clone()))]),
    ));
    let main_uri = format!("{root}/main.pel");
    let d = diagnostics(&open(&mut s, &main_uri, main_src));
    assert!(d.iter().all(|(_, m)| m.is_empty()), "{d:?}");
    // The first query read the disk; a file added now is not seen until the next edit, which is
    // what keeps a hover from walking the whole workspace again.
    s.handle(&request(2, "textDocument/hover", at(&main_uri, 0, 4)));
    assert!(!s.disk.borrow().is_empty());
    s.handle(&note(
        "textDocument/didChange",
        obj(vec![
            ("textDocument", doc(&main_uri)),
            (
                "contentChanges",
                Json::Arr(vec![obj(vec![("text", text(main_src))])]),
            ),
        ]),
    ));
    s.handle(&request(3, "textDocument/hover", at(&main_uri, 0, 4)));
    assert!(!s.disk.borrow().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn highlights_workspace_symbols_folding_and_selection() {
    let mut s = Server::new();
    open(&mut s, URI, SRC);
    // `add` is declared on line 0 and called on line 2.
    let r = result(s.handle(&request(
        1,
        "textDocument/documentHighlight",
        at(URI, 2, 14),
    )));
    let lines: Vec<i64> = r
        .arr()
        .unwrap()
        .iter()
        .filter_map(|h| h.get("range")?.get("start")?.get("line")?.int())
        .collect();
    assert_eq!(lines, vec![0, 2], "{r:?}");
    // The declaration is marked as a write.
    assert_eq!(r.arr().unwrap()[0].get("kind").and_then(Json::int), Some(3));

    let r = result(s.handle(&request(
        2,
        "workspace/symbol",
        obj(vec![("query", text("ad"))]),
    )));
    let names: Vec<&str> = r
        .arr()
        .unwrap()
        .iter()
        .filter_map(|x| x.get("name").and_then(Json::str))
        .collect();
    assert!(names.contains(&"add"), "{names:?}");
    assert!(!names.contains(&"main"), "{names:?}");

    // `fn main() {` .. `}` spans lines 1 to 4: it folds lines 1 to 3.
    let r = result(s.handle(&request(
        3,
        "textDocument/foldingRange",
        obj(vec![("textDocument", doc(URI))]),
    )));
    let folds: Vec<(i64, i64)> = r
        .arr()
        .unwrap()
        .iter()
        .filter_map(|f| Some((f.get("startLine")?.int()?, f.get("endLine")?.int()?)))
        .collect();
    assert_eq!(folds, vec![(1, 3)], "{r:?}");

    // The selection around `x` in `add(1, 2)` widens: word, inside the call, the call, the body.
    let r = result(s.handle(&request(
        4,
        "textDocument/selectionRange",
        obj(vec![
            ("textDocument", doc(URI)),
            ("positions", Json::Arr(vec![pos(2, 20)])),
        ]),
    )));
    let mut depth = 0;
    let mut node = r.arr().unwrap()[0].clone();
    let mut last_start = i64::MAX;
    while node != Json::Null {
        let start = node.get("range").unwrap().get("start").unwrap();
        let (l, c) = (
            start.get("line").and_then(Json::int).unwrap(),
            start.get("character").and_then(Json::int).unwrap(),
        );
        assert!(l * 1000 + c <= last_start, "ranges must widen");
        last_start = l * 1000 + c;
        depth += 1;
        node = node.get("parent").cloned().unwrap_or(Json::Null);
    }
    assert!(depth >= 4, "depth {depth}");
}

#[test]
fn inlay_hints_type_and_implementation_and_range_formatting() {
    let mut s = Server::new();
    open(&mut s, URI, SRC);
    // `const x = add(1, 2)`: a type after `x`, and the parameter names before the arguments.
    let r = result(s.handle(&request(
        1,
        "textDocument/inlayHint",
        obj(vec![
            ("textDocument", doc(URI)),
            ("range", obj(vec![("start", pos(0, 0)), ("end", pos(5, 0))])),
        ]),
    )));
    let labels: Vec<String> = r
        .arr()
        .unwrap()
        .iter()
        .filter_map(|h| h.get("label").and_then(Json::str).map(String::from))
        .collect();
    assert_eq!(labels, vec![": int", "a:", "b:"], "{r:?}");

    // Type definition and implementations.
    let src = "interface shape {\n    fn area(self) -> int\n}\nstruct sq { side: int }\nimpl shape for sq {\n    fn area(self) -> int = self.side * self.side\n}\nfn main() {\n    const s = sq { side: 2 }\n    print(s.area())\n}\n";
    let uri = "file:///work/shapes.pel";
    let d = diagnostics(&open(&mut s, uri, src));
    assert!(d.iter().all(|(_, m)| m.is_empty()), "{d:?}");
    let r = result(s.handle(&request(2, "textDocument/typeDefinition", at(uri, 8, 10))));
    assert_eq!(
        r.get("range")
            .unwrap()
            .get("start")
            .unwrap()
            .get("line")
            .and_then(Json::int),
        Some(3),
        "{r:?}"
    );
    let r = result(s.handle(&request(3, "textDocument/implementation", at(uri, 0, 12))));
    assert_eq!(r.arr().unwrap().len(), 1, "{r:?}");
    let r = result(s.handle(&request(4, "textDocument/implementation", at(uri, 1, 8))));
    assert_eq!(r.arr().unwrap().len(), 1, "{r:?}");

    // Range formatting changes only what the formatter changes, and only near the range.
    let messy = "fn a() {\n    print(1)\n}\nfn b()   {\nprint(2)\n}\n";
    let uri2 = "file:///work/messy.pel";
    open(&mut s, uri2, messy);
    let mut fmt = |l1: i64, l2: i64| {
        result(s.handle(&request(
            5,
            "textDocument/rangeFormatting",
            obj(vec![
                ("textDocument", doc(uri2)),
                (
                    "range",
                    obj(vec![("start", pos(l1, 0)), ("end", pos(l2, 0))]),
                ),
                ("options", obj(vec![])),
            ]),
        )))
    };
    assert_eq!(fmt(3, 5).arr().unwrap().len(), 1);
    assert_eq!(fmt(0, 2).arr().unwrap().len(), 0);
}

#[test]
fn call_hierarchy_code_lens_and_source_actions() {
    let mut s = Server::new();
    let src = "import { sqrt } = std.math\nfn helper(x: int) -> int = x + 1\nfn twice(x: int) -> int {\n    helper(helper(x))\n}\nfn main() {\n    print(twice(1))\n}\n";
    let uri = "file:///work/calls.pel";
    open(&mut s, uri, src);
    // The hierarchy of `twice`: `main` calls it, and it calls `helper`.
    let item = result(s.handle(&request(
        1,
        "textDocument/prepareCallHierarchy",
        at(uri, 2, 4),
    )));
    let item = item.arr().unwrap()[0].clone();
    assert_eq!(item.get("name").and_then(Json::str), Some("twice"));
    let incoming = result(s.handle(&request(
        2,
        "callHierarchy/incomingCalls",
        obj(vec![("item", item.clone())]),
    )));
    let names: Vec<&str> = incoming
        .arr()
        .unwrap()
        .iter()
        .filter_map(|c| c.get("from")?.get("name")?.str())
        .collect();
    assert_eq!(names, vec!["main"], "{incoming:?}");
    let outgoing = result(s.handle(&request(
        3,
        "callHierarchy/outgoingCalls",
        obj(vec![("item", item)]),
    )));
    let calls = outgoing.arr().unwrap();
    assert_eq!(calls.len(), 1, "{outgoing:?}");
    assert_eq!(
        calls[0].get("to").unwrap().get("name").and_then(Json::str),
        Some("helper")
    );
    // Two calls to `helper` in one place group together.
    assert_eq!(
        calls[0]
            .get("fromRanges")
            .and_then(Json::arr)
            .map(<[Json]>::len),
        Some(2)
    );

    // Code lens: `helper` is used twice, `twice` once.
    let lens = result(s.handle(&request(
        4,
        "textDocument/codeLens",
        obj(vec![("textDocument", doc(uri))]),
    )));
    let titles: Vec<&str> = lens
        .arr()
        .unwrap()
        .iter()
        .filter_map(|l| l.get("command")?.get("title")?.str())
        .collect();
    assert!(titles.contains(&"2 references"), "{titles:?}");
    assert!(titles.contains(&"1 reference"), "{titles:?}");

    // The unused import goes with one source action.
    let acts = result(s.handle(&request(
        5,
        "textDocument/codeAction",
        obj(vec![
            ("textDocument", doc(uri)),
            ("range", obj(vec![("start", pos(7, 0)), ("end", pos(7, 0))])),
            (
                "context",
                obj(vec![
                    ("diagnostics", Json::Arr(vec![])),
                    ("only", Json::Arr(vec![text("source.organizeImports")])),
                ]),
            ),
        ]),
    )));
    let acts = acts.arr().unwrap();
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert_eq!(
        acts[0].get("kind").and_then(Json::str),
        Some("source.organizeImports")
    );
}

#[test]
fn refactors_extract_and_inline_and_the_lens_commands() {
    let mut s = Server::new();
    let src = "fn main() {\n    const a = 3\n    const b = a * 2 + 1\n    print(b)\n}\n";
    let uri = "file:///work/refactor.pel";
    let d = diagnostics(&open(&mut s, uri, src));
    assert!(d.iter().all(|(_, m)| m.is_empty()), "{d:?}");
    let actions = |s: &mut Server, id: i64, a: (i64, i64), b: (i64, i64)| {
        result(s.handle(&request(
            id,
            "textDocument/codeAction",
            obj(vec![
                ("textDocument", doc(uri)),
                (
                    "range",
                    obj(vec![("start", pos(a.0, a.1)), ("end", pos(b.0, b.1))]),
                ),
                ("context", obj(vec![("diagnostics", Json::Arr(vec![]))])),
            ]),
        )))
    };
    let titles = |r: &Json| -> Vec<String> {
        r.arr()
            .unwrap()
            .iter()
            .filter_map(|x| x.get("title").and_then(Json::str).map(String::from))
            .collect()
    };
    // `a * 2 + 1` selected: both extractions are offered.
    let r = actions(&mut s, 1, (2, 14), (2, 23));
    let t = titles(&r);
    assert!(t.contains(&"Extract to constant".to_string()), "{t:?}");
    assert!(t.contains(&"Extract to function".to_string()), "{t:?}");
    let f = r
        .arr()
        .unwrap()
        .iter()
        .find(|x| x.get("title").and_then(Json::str) == Some("Extract to function"))
        .unwrap();
    let edits = f
        .get("edit")
        .unwrap()
        .get("changes")
        .unwrap()
        .get(uri)
        .unwrap()
        .arr()
        .unwrap();
    let new_text: Vec<&str> = edits
        .iter()
        .filter_map(|e| e.get("newText").and_then(Json::str))
        .collect();
    assert!(
        new_text[0].starts_with("fn extracted(a: int) -> int {"),
        "{new_text:?}"
    );
    assert_eq!(new_text[1], "extracted(a)");

    // The cursor on `a` offers to inline it (one use, no call).
    let r = actions(&mut s, 2, (1, 11), (1, 11));
    assert!(
        titles(&r).contains(&"Inline constant `a`".to_string()),
        "{r:?}"
    );

    // The lens commands: run `main`, show the references.
    let lens = result(s.handle(&request(
        3,
        "textDocument/codeLens",
        obj(vec![("textDocument", doc(uri))]),
    )));
    let cmds: Vec<&str> = lens
        .arr()
        .unwrap()
        .iter()
        .filter_map(|l| l.get("command")?.get("command")?.str())
        .collect();
    assert!(
        cmds.contains(&"pelago.run") && cmds.contains(&"pelago.showReferences"),
        "{cmds:?}"
    );
}

fn run_lenses(s: &mut Server, uri: &str) -> Vec<(String, i64)> {
    let lens = result(s.handle(&request(
        9,
        "textDocument/codeLens",
        obj(vec![("textDocument", doc(uri))]),
    )));
    lens.arr()
        .unwrap()
        .iter()
        .filter(|l| {
            l.get("command")
                .and_then(|c| c.get("command"))
                .and_then(Json::str)
                == Some("pelago.runTest")
        })
        .map(|l| {
            let args = l
                .get("command")
                .unwrap()
                .get("arguments")
                .and_then(Json::arr)
                .unwrap();
            let line = l
                .get("range")
                .unwrap()
                .get("start")
                .unwrap()
                .get("line")
                .and_then(Json::int)
                .unwrap();
            (args[1].str().unwrap().to_string(), line)
        })
        .collect()
}

#[test]
fn tests_in_the_tests_folder_get_a_run_lens_and_other_files_do_not() {
    let dir = std::env::temp_dir().join(format!("pelago-lsp-tests-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    let blocks =
        "fn add(a: int, b: int) -> int = a + b\ntest \"adds\" {\n    assert(add(1, 2) == 3)\n}\n";
    let plain = "fn main() {\n    assert(1 + 1 == 2)\n}\n";
    std::fs::write(dir.join("tests/maths.pel"), blocks).unwrap();
    std::fs::write(dir.join("tests/plain.pel"), plain).unwrap();
    std::fs::write(dir.join("src.pel"), blocks).unwrap();
    let root = path_to_uri(&dir);
    let mut s = Server::new();
    s.handle(&request(
        1,
        "initialize",
        obj(vec![("rootUri", text(root.clone()))]),
    ));
    // Blocks in a tests file: one lens per block, on the `test` word.
    let uri = format!("{root}/tests/maths.pel");
    open(&mut s, &uri, blocks);
    assert_eq!(
        run_lenses(&mut s, &uri),
        vec![("tests.maths: adds".to_string(), 1)]
    );
    // A tests file without blocks: its `main` is the test.
    let uri = format!("{root}/tests/plain.pel");
    open(&mut s, &uri, plain);
    assert_eq!(
        run_lenses(&mut s, &uri),
        vec![("tests.plain".to_string(), 0)]
    );
    // Blocks in an ordinary file are not run, so no lens.
    let uri = format!("{root}/src.pel");
    open(&mut s, &uri, blocks);
    assert!(run_lenses(&mut s, &uri).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn completion_after_a_number_type_name_offers_its_constants() {
    let mut s = started();
    open(&mut s, URI, "fn main() {\n    const m = int.\n}\n");
    let r = result(s.handle(&request(2, "textDocument/completion", at(URI, 1, 18))));
    let items = r.arr().or_else(|| r.get("items").and_then(Json::arr));
    let labels: Vec<String> = items
        .unwrap_or(&[])
        .iter()
        .filter_map(|i| i.get("label").and_then(Json::str).map(str::to_string))
        .collect();
    for want in ["MIN", "MAX", "BITS"] {
        assert!(labels.contains(&want.to_string()), "{labels:?}");
    }
}

#[test]
fn hover_and_completion_explain_what_they_name() {
    let mut s = started();
    let src = "//~ Adds two numbers.\nfn add(a: int, b: int) -> int { a + b }\nfn main() {\n    var xs: [int] = [1]\n    xs.push!(add(1, 2))\n}\n";
    open(&mut s, URI, src);
    let mut hover = |line: i64, col: i64| -> String {
        let r = result(s.handle(&request(2, "textDocument/hover", at(URI, line, col))));
        r.get("contents")
            .and_then(|c| c.get("value"))
            .and_then(Json::str)
            .unwrap()
            .to_string()
    };
    // A keyword, a built-in type, a method of the library and a documented function.
    assert!(hover(3, 5).contains("can be changed"));
    let int = hover(3, 13);
    assert!(
        int.contains("64-bit") && int.contains("checkedAdd"),
        "{int}"
    );
    let push = hover(4, 8);
    assert!(push.contains("Appends `item`"), "{push}");
    let add = hover(4, 14);
    assert!(add.contains("Adds two numbers."), "{add}");

    let items = result(s.handle(&request(3, "textDocument/completion", at(URI, 4, 7))));
    let push = items
        .arr()
        .unwrap()
        .iter()
        .find(|i| i.get("label").and_then(Json::str) == Some("push"))
        .unwrap();
    let detail = push.get("detail").and_then(Json::str).unwrap();
    assert!(detail.starts_with("fn push("), "{detail}");
    assert!(push.get("documentation").is_some());
}

#[test]
fn comments_above_a_declaration_are_its_documentation() {
    use super::docs::comment_above;
    let src = "/// ---- Group ----\n//~ One.\n/// Two.\n@inline_always\nfn f() {}\n";
    assert_eq!(comment_above(src, src.find("f()").unwrap()), "One.\nTwo.");
    let block = "//~* A block\n    of docs. *~//\nfn g() {}\n";
    assert_eq!(
        comment_above(block, block.find("g()").unwrap()),
        "A block\nof docs."
    );
}

/// A monorepo as `islet install` leaves it: `apps/cli` imports the member `packages/vault` and the
/// installed package `units`; `apps/other` imports nothing.
fn monorepo(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("pelago-lsp-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    let user = "import vault.digest\nimport units.length\n\nfn main() {\n    print(digest.size() + length.one())\n}\n";
    for (path, text) in [
        ("deps/map.yaml", "format: 1\n\npackages:\n  units@1.0.0:\n    dir: units@1.0.0\n\nmembers:\n  apps/cli:\n    imports:\n      units: units@1.0.0\n      vault: member:packages/vault\n  apps/other: {}\n  packages/vault: {}\n"),
        ("deps/units@1.0.0/length.pel", "pub fn one() -> int {\n    1\n}\n"),
        ("packages/vault/digest.pel", "pub fn size() -> int {\n    32\n}\n"),
        ("apps/cli/main.pel", user),
        ("apps/other/main.pel", user),
    ] {
        let p = d.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    d
}

fn started_in(root: &std::path::Path) -> Server {
    let mut s = Server::new();
    s.handle(&request(
        1,
        "initialize",
        obj(vec![("rootUri", text(path_to_uri(root)))]),
    ));
    s
}

fn open_file(s: &mut Server, path: &std::path::Path) -> Vec<(String, Vec<String>)> {
    let src = std::fs::read_to_string(path).unwrap();
    diagnostics(&open(s, &path_to_uri(path), &src))
}

#[test]
fn a_member_is_checked_with_what_it_imports() {
    let d = monorepo("member");
    for root in [d.clone(), d.join("apps/cli")] {
        let mut s = started_in(&root);
        assert_eq!(open_file(&mut s, &d.join("apps/cli/main.pel")), Vec::new());
    }
    // Go to definition opens the file of the imported package.
    let mut s = started_in(&d);
    let uri = path_to_uri(&d.join("apps/cli/main.pel"));
    open_file(&mut s, &d.join("apps/cli/main.pel"));
    for (col, file) in [
        (17, "packages/vault/digest.pel"),
        (35, "deps/units@1.0.0/length.pel"),
    ] {
        let r = result(s.handle(&request(2, "textDocument/definition", at(&uri, 4, col))));
        assert_eq!(
            r.get("uri").and_then(Json::str),
            Some(path_to_uri(&d.join(file)).as_str())
        );
    }
}

#[test]
fn a_member_cannot_use_what_it_does_not_declare() {
    let d = monorepo("undeclared");
    let mut s = started_in(&d);
    let other = open_file(&mut s, &d.join("apps/other/main.pel"));
    assert!(
        other[0]
            .1
            .iter()
            .any(|m| m.contains("no module or package `vault`")),
        "{other:?}"
    );
    // Another package's check leaves those in place.
    let shown = open_file(&mut s, &d.join("apps/cli/main.pel"));
    let cli = path_to_uri(&d.join("apps/cli/main.pel"));
    let other = path_to_uri(&d.join("apps/other/main.pel"));
    assert!(
        shown
            .iter()
            .all(|(u, m)| *u != cli && (*u != other || !m.is_empty())),
        "{shown:?}"
    );
}

#[test]
fn an_edit_in_a_sibling_rechecks_its_users() {
    let d = monorepo("sibling");
    let mut s = started_in(&d);
    open_file(&mut s, &d.join("apps/cli/main.pel"));
    // Unsaved: `size` is renamed away in the editor only.
    let vault = path_to_uri(&d.join("packages/vault/digest.pel"));
    let shown = diagnostics(&open(
        &mut s,
        &vault,
        "pub fn length() -> int {\n    32\n}\n",
    ));
    let cli = path_to_uri(&d.join("apps/cli/main.pel"));
    assert!(
        shown
            .iter()
            .any(|(u, m)| *u == cli && m.iter().any(|m| m.contains("size"))),
        "{shown:?}"
    );
}

#[test]
fn a_stale_deps_folder_is_reported_until_installed() {
    let d = monorepo("stale");
    std::fs::write(d.join("islet.lock"), "packages:\n  gone@1.0.0: {}\n").unwrap();
    let mut s = started_in(&d);
    let shown = open_file(&mut s, &d.join("apps/cli/main.pel"));
    assert!(shown[0].1[0].contains("run `islet install`"), "{shown:?}");
    std::fs::remove_file(d.join("islet.lock")).unwrap();
    let shown = diagnostics(&s.handle(&note("workspace/didChangeWatchedFiles", obj(vec![]))));
    assert!(shown.iter().all(|(_, m)| m.is_empty()), "{shown:?}");
}

#[test]
fn rename_reaches_the_members_that_use_the_name() {
    let d = monorepo("member-rename");
    let mut s = started_in(&d);
    let cli = d.join("apps/cli/main.pel");
    let vault = d.join("packages/vault/digest.pel");
    open_file(&mut s, &cli);
    open_file(&mut s, &vault);
    // From the declaration (`pub fn size`) and from a use in the other member.
    for (uri, line, col) in [(path_to_uri(&vault), 0, 8), (path_to_uri(&cli), 4, 18)] {
        let mut params = at(&uri, line, col);
        if let Json::Obj(fields) = &mut params {
            fields.push(("newName".to_string(), text("length")));
        }
        let r = result(s.handle(&request(3, "textDocument/rename", params)));
        let changes = r.get("changes").expect("changes");
        for file in [&vault, &cli] {
            let edits = changes.get(&path_to_uri(file)).and_then(Json::arr);
            assert_eq!(edits.map(|e| e.len()), Some(1), "{r:?}");
        }
    }
}

#[test]
fn errors_in_an_imported_file_show_without_opening_it() {
    let d = monorepo("dep-errors");
    std::fs::write(
        d.join("packages/vault/digest.pel"),
        "pub fn size() -> int {\n    nothing\n}\n",
    )
    .unwrap();
    let mut s = started_in(&d);
    let shown = open_file(&mut s, &d.join("apps/cli/main.pel"));
    let vault = path_to_uri(&d.join("packages/vault/digest.pel"));
    assert!(
        shown.iter().any(|(u, m)| *u == vault && !m.is_empty()),
        "{shown:?}"
    );
}

#[test]
fn hover_shows_the_width_of_a_bit_field() {
    let mut s = started();
    let src = "@c struct p {\n    x: uint32 : 4\n    _: uint32 : 2\n}\nfn main() {\n    const q = p { x: 1 }\n    const y = q.x\n}\n";
    open(&mut s, URI, src);
    let r = result(s.handle(&request(2, "textDocument/hover", at(URI, 6, 17))));
    let v = r
        .get("contents")
        .and_then(|c| c.get("value"))
        .and_then(Json::str)
        .unwrap();
    assert!(v.contains("(field) x: uint32 : 4"), "{v}");
}

#[test]
fn errors_point_at_their_causes_and_offer_repairs() {
    let mut s = started();
    let src = "enum light { red, green }\n\
               fn add(a: int, b: int) -> int = a + b\n\
               fn go(l: light) {\n    switch l {\n        case .red: print(\"stop\")\n    }\n}\n\
               fn main() {\n    add(1)\n    var xs = [1]\n    var ys = xs\n    print(\"#(xs.len()) #(ys.len())\")\n}\n";
    let sent = open(&mut s, URI, src);
    let shown = sent
        .iter()
        .find_map(|m| m.get("params")?.get("diagnostics")?.arr())
        .unwrap();
    let related: Vec<(i64, String)> = shown
        .iter()
        .filter_map(|d| d.get("relatedInformation")?.arr())
        .flatten()
        .map(|r| {
            let range = r.get("location").unwrap().get("range").unwrap();
            let line = range.get("start").unwrap().get("line").unwrap();
            let words = r.get("message").and_then(Json::str).unwrap();
            (line.int().unwrap(), words.to_string())
        })
        .collect();
    for want in [(1, "`add` is declared here"), (10, "`xs` is moved here")] {
        assert!(
            related.contains(&(want.0, want.1.to_string())),
            "{related:?}"
        );
    }
    let fixes = code_actions(&mut s, URI, 0, 0, 0);
    assert!(fixes.is_empty(), "{fixes:?}");
    let case = code_actions(&mut s, URI, 3, 11, 11);
    assert_eq!(case[0].0, "Add the case `.green`");
    assert_eq!(case[0].2, "        case .green: panic(\"not handled\")\n");
    let copy = code_actions(&mut s, URI, 11, 13, 13);
    assert_eq!(copy[0].2, "copy ");
}

#[test]
fn broken_promises_show_on_open_and_save_but_not_while_typing() {
    let src =
        "@checkfree\nfn get(a: [int], i: int) -> int = a[i]\nfn main() { print(get([1], 0)) }\n";
    let mut s = Server::new();
    let shown = |out: Vec<Json>| out.iter().map(Json::dump).collect::<String>();
    assert!(shown(open(&mut s, URI, src)).contains("E0602"));
    let change = obj(vec![("text", text(format!("{src}/// more\n")))]);
    let change = note(
        "textDocument/didChange",
        obj(vec![
            ("textDocument", doc(URI)),
            ("contentChanges", Json::Arr(vec![change])),
        ]),
    );
    assert!(!shown(s.handle(&change)).contains("E0602"));
    let save = note(
        "textDocument/didSave",
        obj(vec![("textDocument", doc(URI))]),
    );
    let out = shown(s.handle(&save));
    assert!(out.contains("E0602"), "{out}");
}

#[test]
fn a_deprecated_name_is_struck_through_and_has_a_quick_fix() {
    let mut s = Server::new();
    let src = "fn add(a: int) -> int = a\n\n@deprecated(\"use add\")\nfn plus(a: int) -> int = add(a)\n\nfn main() { print(plus(1)) }\n";
    let uri = "file:///work/deprecated.pel";
    let published = open(&mut s, uri, src);
    let shown = published
        .iter()
        .find_map(|m| m.get("params")?.get("diagnostics")?.arr()?.first().cloned())
        .expect("a warning");
    let tags = shown.get("tags").and_then(Json::arr).expect("tags");
    assert_eq!(tags[0].int(), Some(2), "{shown:?}");
    let actions = result(s.handle(&request(
        1,
        "textDocument/codeAction",
        obj(vec![
            ("textDocument", doc(uri)),
            (
                "range",
                obj(vec![("start", pos(5, 19)), ("end", pos(5, 19))]),
            ),
            ("context", obj(vec![("diagnostics", Json::Arr(vec![]))])),
        ]),
    )));
    let titles: Vec<&str> = actions
        .arr()
        .unwrap()
        .iter()
        .filter_map(|a| a.get("title")?.str())
        .collect();
    assert!(titles.contains(&"Write `add(1)`"), "{titles:?}");
}
