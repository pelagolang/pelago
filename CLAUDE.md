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
- Dependencies between packages go one way, in the order of the table in `README.md`. No cycles.
- Trees, types and IR are lists addressed by `uint32` ids. Per-compile state is one context value passed `inout`; library packages have no module `var`.
- Mistakes in the user's program become diagnostics, file and process failures return `result`, and a broken invariant panics.
- Work branches start from `self-hosting` and pull requests target it. Commit subjects and titles follow `docs/contributing/commits.md`.
