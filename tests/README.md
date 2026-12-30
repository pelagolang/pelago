# Tests of the whole compiler

| Folder | Holds |
| --- | --- |
| `run/` | `.pel` programs with their `.out` files, built natively and run in the interpreter |
| `syntax/` | golden syntax trees |
| `errors/` | programs that must be refused, with the expected output |
| `ffi/`, `link/` | C sources and the programs that use them |

The tests of one package are in that package's `tests/` folder. Files arrive with the part of the port they check.
