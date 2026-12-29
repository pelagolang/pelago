# Pelago, written in Pelago

This branch holds the self-hosted Pelago compiler, targeting v1. It is an [Islet](https://github.com/pelagolang/islet) monorepo. The compiler written in Rust, which builds this code, lives on `main`.

Status: a skeleton. Every package builds, and none of the compiler is written yet.

## Layout

| Package | Holds | Uses |
| --- | --- | --- |
| `libs/source` | Source files, spans and diagnostics | |
| `libs/syntax` | Tokens, lexer, syntax tree and parser | `source` |
| `libs/semantics` | Names, types, ownership and compile-time values | `source`, `syntax` |
| `libs/ir` | Lowering to the intermediate representation, and its verifier | `source`, `syntax`, `semantics` |
| `libs/codegen` | Machine code and executables | `ir` |
| `apps/pelagoc` | The compiler | all of the above |
| `apps/pelago` | The tool people run | |

## Building

You need `pelago` and `islet`. In PowerShell:

```powershell
& ([scriptblock]::Create((irm https://pelagolang.github.io/install.ps1))) -Channel nightly
& ([scriptblock]::Create((irm https://pelagolang.github.io/islet/install.ps1))) -Channel nightly
```

Then, at the root of this branch:

```powershell
islet install .          # link the packages into deps/
islet run check .        # type check every package
islet run build .        # build the programs into .islet/out/
pelago fmt libs apps     # format
```

## Adding to it

- A new package is a folder under `libs/` or `apps/` with an `islet.yaml`. After changing members or dependencies, run `islet lock .` and `islet install .`, and commit `islet.lock`.
- Import another package's module as `import syntax.lexer`, and list the package under `dependencies`.
- Branches for this work start from `self-hosting`, and pull requests target it.

## License

MIT OR Apache-2.0, at your option. See `LICENSE-MIT` and `LICENSE-APACHE`.
