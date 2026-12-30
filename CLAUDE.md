# CLAUDE.md

Guide for working in this repository.

## What this is

A new self-hosting systems language called **Pelago** (from *pelagos*, "the open sea"). Source files end in `.pel`.
The crate and the one tool are both called `pelago` (the lexer, parser and checker are its parts). We are in Phase 0 (design on paper) with the first Phase 1 code started.
Read `README.md`. Maintainer planning notes are not kept in this repository.

## Commands

```
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo run -- keywords            # list keywords (hard and soft)
cargo run -- tokens              # list operators
cargo run -- explain [E0501]     # the page of an error code (docs/errors/), or the list of codes
cargo run -- std [--json]        # list the std modules by group (the tree the website shows)
cargo run -- lex <file>          # print tokens, report lexer errors (`-` reads stdin)
cargo run -- lex-bench <file>    # time the lexer alone
cargo run -- parse <file>        # print the syntax tree, report errors
cargo run -- parse-bench <file>  # time lexing plus parsing
cargo run -- check <path>...     # parse, resolve names and check types of files or directories (several share one process)
cargo run -- api <dir>             # public declarations of a package, one per line (used by `islet update`)
cargo run -- capabilities <dir>    # what a package can reach (net, files, process, ..., unsafe, c, syscall), with where (`--json`)
cargo run -- test <path>         # run the tests in `tests/` (`test` blocks, or a file's `main`; `--filter`, `--list`, `--json`, `--cache <dir>` skips passes whose code is unchanged)
cargo run -- ir <path>           # check, lower to the IR, verify and print it
cargo run -- run <path>          # build machine code and run `main` (`--interp` = IR interpreter, with `--opt` and `--stats`)
# `run --cache` (or `PELAGO_CACHE=1`) keeps the executable and runs it again while the sources, flags and compiler are unchanged
# `build --cache` and `run --cache` also keep what the optimiser made of each function (`.pmir` files), so a rebuild redoes only what changed
# `run --profile-out=<file>` measures a run (in the interpreter); `build --profile-use=<file>` inlines the calls it shows to be hot
# `run --sandbox` runs untrusted code in a child: no files, `--fuel=`, `--memory-mb=`, `--timeout-ms=`, a JSON outcome
# `ir`, `run` and `build` also take `--timings` (per-phase milliseconds on stderr)
# `check`, `ir`, `run`, `build` and `test` print errors with their source lines; `--error-format=full|short|json` and `--color=auto|always|never` change that (`diag.rs`)
cargo run --bin pelagoc -- [--check | --emit=ir] [-o out] <path>   # the compiler binary: check, print IR, or write an executable (same code as `pelago check/ir/build`, which hand over to the `pelagoc` beside them when it is from the same build: `driver.rs`)
# `build` and `run` take `--cpu=x86-64-v2|x86-64-v3|armv8.2|native`: the oldest CPU the program runs on (`rtCheckCpu` in `core` stops an older one)
# `build --jit` makes an executable that compiles its program when it starts (`embed.rs`, the `pelago-runner` binary)
cargo run -- build [-o out] <path>   # native executable, optimised by default (`--no-opt`, `--target=windows`, `--arch=aarch64` (Linux and Windows), `--leak-check`, `--symbols`); `run --native` builds and runs
# `build --lib[=static]` makes a library of the `@export` functions; `--concurrent` lets its callers run at once (no module `var`, tasks, channels or locks)
python3 bench/harness/run.py [--runs N] [--size small,medium,large] [--save] [name ...]   # full benchmark harness (gcc, clang, tcc, g++, rustc; time, compile time, size, memory)
cargo run -- fmt [--check] <path>   # format .pel files in place (`-` filters stdin)
cargo run -- highlight <file>    # colour a `.pel` file (`--ansi`, `--html`, `--html-page`, `--plain`, `--theme dark|light`)
cargo run -- lsp                  # the language server (stdio)
cargo run -- serve                # warm server: JSON requests (check, ir, build, run, test) on stdin, answers on stdout (`serve/mod.rs`)
cargo run -- grammar             # print the generated TextMate grammar; `keywords --json` prints the word lists
BLESS=1 cargo test editors       # regenerate editors/textmate after a keyword change
BLESS=1 cargo test               # rewrite compiler/tests/golden/*.ast after an intended syntax change
```

CI (`.github/workflows/ci.yml`) runs the first three. Keep them green before pushing.

## Layout

- `compiler/src/`: the stage 0 compiler in Rust (`keyword.rs`, `token.rs`, `span.rs`, `lexer.rs`, `ast.rs`, `ast_print.rs`, `visit.rs`, `check.rs`, `fmt/`, `package.rs`, `parser/`, `resolve/`, `types.rs`, `typecheck/`, `values/`, `ir/`, `lower/`, `lsp/`, `native/`, `main.rs` (the `pelago` tool), `bin_pelagoc.rs` (the `pelagoc` compiler), `cli.rs` (compile commands both share); the library: the `core` package, `compiler/core/core.pel` as its index with the modules in `compiler/core/core/`, and `std` in `compiler/std/`; each has a `tests/` directory of `.pel` programs with their expected `.out`, run by `library_test_suites`).
- `compiler/tests/`: integration tests. Every file in `examples/*.pel` must lex and parse without errors and match its golden tree.
- `examples/`: sample source files. Keep `tour.pel` in step with the syntax decisions. `examples/programs/` holds real programs that must type check cleanly.
- `editors/`: the TextMate grammar (generated, with a test that keeps it in step with `keyword.rs`) (the VS Code extension lives in `pelagolang/vscode-pelago`).
- `docs/contributing/`: commit and PR conventions.

## Keeping things in step

- The keyword list in `compiler/src/keyword.rs` and the website's keyword reference describe the same words. Change both together.
- A new operator needs an entry in the `puncts!` table in `token.rs` **and** the match in `Lexer::punct`
  in `lexer.rs`. The test `every_punctuation_lexes_alone` enforces this.
- New syntax needs: the parser (`parser/`), the printer (`ast_print.rs`), the tree walker (`visit.rs`), any syntax rule (`check.rs`), a line in `examples/tour.pel`, a test in
  `parser/tests.rs`, and `BLESS=1 cargo test` to refresh the golden trees (review the diff).
- When a language decision is made, record it in the website's language reference in the same change.
- Words we dropped must not come back (`class`, `match`, `when`, `extern`, `comptime`, `inline`, word
  operators, exceptions, `null`). A test guards some of them.

## Code conventions

- Rust 2021, **no external dependencies**. Compile speed is a project goal, so ask before adding one.
- The lexer never panics and never returns a failure: bad input becomes an error token plus a `LexError`.
  Keep its invariants and the random-input test passing.
- Hard keywords are reserved everywhere. Soft keywords (`from`, `to`, `step`, `it`, `type`, `init`, ...) are
  identifiers to the lexer and are checked by the parser where they matter. Common names stay soft.
- Tokens stay small (at most 16 bytes) and never store their text; slice the source with the span.
- Match the surrounding style: module docs (`//!`) explain the rules, tests sit in the same file.

## Language decisions to respect

In short: compiled with our own backend, no GC, no runtime;
value semantics with `let` / `inout` / `sink` access modes (`inout` and `sink` repeated at the call site,
`c.bump!()` changes and `c.close!!()` consumes a receiver); no exceptions (`result`, `option`, `?`);
no null (`none`); symbol operators only; `fn`, `const`, `var`; lowercase type names; `obj` with
inheritance written `:`; one `switch` for pattern matching; `~>` closures; `#name` / `#(expr)` in strings;
`meta` for compile-time code; `pub` / `priv`.

## How we work with the owner

- Propose with a recommendation and the trade-offs, then let the owner decide. Drafts end with numbered
  questions. Record the answers in the docs.
- The owner wants a language with its own voice, not a copy of another one, but also familiarity where it
  helps. Be honest about costs, push back with reasons once, then follow the decision.
- The name Pelago is settled. For any new name (a package, a tool, a release), search the web for clashes before proposing.
- Keep chat answers short and well organised; the owner reads the docs for detail.
- The owner is budget-conscious. Do not start large work (for example the parser) unless asked.

## Git

- Commit subjects and PR titles use Conventional Commits: `type(scope): summary` with `feat`, `fix`, `perf`, `refactor`, `docs`, `test`, `chore`, `ci`, `build`; `!` or a `BREAKING CHANGE:` footer for breaking changes. See `docs/contributing/commits.md`; CI lints it.
- Branches are `<author>/<type>/<short-name>` (for example `claude/docs/dev-workflow`). Open a pull request with the repo template when the owner asks for one.
- The owner switches GitHub's default branch (Settings, General, Default branch); the tools here cannot.
