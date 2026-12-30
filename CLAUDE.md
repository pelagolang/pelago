# CLAUDE.md

This branch is the Pelago compiler written in Pelago, as an Islet monorepo. The compiler written in Rust is on `main`, and it is the reference: each part here must produce identical output.

## Commands

```
islet lock .            # after changing members or dependencies; commit islet.lock
islet install .
islet run check .
islet run build .
islet run test .
pelago fmt libs apps
```

## Rules

- Each module says which file of `compiler/src` on `main` it ports. Translate faithfully first; redesign after v1.
- Keep modules small. When a file would pass about 600 lines, split it into a folder of the same name: `assembler.pel` stays as the front file, and the parts go in `assembler/`. Split by what the parts do, not by line count. Do it while porting, even where the Rust file is one piece. Generated tables are exempt.
- The front file re-exports what other packages use, with a relative path (`pub import { branch } = .assembler.branches`), so they keep writing `import a64.assembler`. A package cannot name itself in an import.
- Apps follow the same rule. `apps/e2e` has a folder for each program it runs, and one file for each subject: `e2e/pelago/ffi.pel`, `e2e/pelagoc/handOff.pel`.
- Dependencies between packages go one way, in the order of the table in `README.md`. No cycles.
- Trees, types and IR are lists addressed by `uint32` ids. Per-compile state is one context value passed `inout`; library packages have no module `var`.
- Mistakes in the user's program become diagnostics, file and process failures return `result`, and a broken invariant panics.
- Work branches start from `self-hosting` and pull requests target it. Commit subjects and titles follow `docs/contributing/commits.md`.
