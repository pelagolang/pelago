# Pelago, written in Pelago

This branch holds the self-hosted Pelago compiler, targeting v1. It is an [Islet](https://github.com/pelagolang/islet) monorepo. The compiler written in Rust, which builds this code, lives on `main`.

Status: scaffolding. Every package and module is in place and builds, and none of the compiler is written yet.

## Layout

| Package | Holds | Uses |
| --- | --- | --- |
| `libs/base` | spans, error codes, diagnostics, YAML, settings, version |  |
| `libs/library` | `core` and `std`, embedded |  |
| `libs/syntax` | tokens, lexer, tree, parser, syntax rules | `base` |
| `libs/expand` | `@derive`, `@regex` and braid code | `base`, `syntax` |
| `libs/modules` | files to packages and modules, dependencies, listings, deprecations | `base`, `syntax`, `expand`, `library` |
| `libs/sema` | names, types, ownership, compile-time values | `base`, `syntax`, `modules` |
| `libs/ir` | the IR, its verifier and forms | `base` |
| `libs/lower` | checked tree to IR | `base`, `syntax`, `modules`, `sema`, `ir` |
| `libs/opt` | optimiser passes and their cache | `base`, `ir` |
| `libs/interp` | the IR interpreter and profiles | `base`, `ir` |
| `libs/machine` | what both CPUs share | `base`, `ir` |
| `libs/x86` | x86-64 code | `base`, `ir`, `machine` |
| `libs/a64` | AArch64 code | `base`, `ir`, `machine` |
| `libs/image` | executables and linking | `base`, `ir`, `machine`, `x86`, `a64` |
| `libs/runtime` | startup and runtime routines | `base`, `ir`, `machine`, `x86`, `a64`, `image` |
| `libs/host` | JIT, loaders, sandbox | `base`, `ir`, `machine`, `x86`, `a64`, `image`, `runtime` |
| `libs/build` | compile commands, run cache, promises | `base`, `syntax`, `modules`, `sema`, `ir`, `lower`, `opt`, `machine`, `x86`, `a64`, `image`, `runtime`, `host` |
| `libs/fmt` | formatter | `base`, `syntax` |
| `libs/highlight` | highlighting and grammar | `base`, `syntax` |
| `libs/testing` | `pelago test` | `base`, `syntax`, `build`, `interp` |
| `libs/lsp` | language server | `base`, `syntax`, `modules`, `sema`, `build`, `fmt`, `highlight` |
| `libs/dap` | debug adapter | `base`, `build`, `interp` |
| `libs/serve` | warm compile server | `base`, `build` |
| `libs/selfupdate` | `pelago self update` |  |
| `apps/pelagoc` | the compiler | `base`, `build` |
| `apps/pelago` | the tool people run | `base`, `syntax`, `modules`, `build`, `interp`, `fmt`, `highlight`, `testing`, `lsp`, `dap`, `serve`, `selfupdate` |
| `apps/runner` | the start of a `build --jit` executable | `base`, `ir`, `opt`, `machine`, `x86`, `a64`, `image`, `runtime`, `host` |
| `apps/e2e` | tests that run the binaries |  |

Other folders: `tests/` (whole-compiler tests), `bench/`, `examples/`, `editors/`, `assets/`, `docs/`, `tools/`.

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
- A module that grows past about 600 lines is split: `assembler.pel` in front, its parts in `assembler/`.
- Branches for this work start from `self-hosting`, and pull requests target it.

## License

MIT OR Apache-2.0, at your option. See `LICENSE-MIT` and `LICENSE-APACHE`.
