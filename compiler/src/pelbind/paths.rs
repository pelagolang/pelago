//! Where headers are found: `-I` directories, the headers a compiler would own (embedded here), then the system's.

use std::path::Path;

/// The headers that ship inside a C compiler, so pelbind ships its own.
const BUILTIN: &[(&str, &str)] = &[
    ("float.h", include_str!("include/float.h")),
    ("limits.h", include_str!("include/limits.h")),
    ("stdalign.h", include_str!("include/stdalign.h")),
    ("stdarg.h", include_str!("include/stdarg.h")),
    ("stdatomic.h", include_str!("include/stdatomic.h")),
    ("stdbool.h", include_str!("include/stdbool.h")),
    ("stddef.h", include_str!("include/stddef.h")),
    ("stdint.h", include_str!("include/stdint.h")),
    ("stdnoreturn.h", include_str!("include/stdnoreturn.h")),
];

/// Stand-ins for headers a system may have; the system's own comes first.
const FALLBACK: &[(&str, &str)] = &[
    ("mm_malloc.h", ""),
    ("mmintrin.h", include_str!("include/mmintrin.h")),
    ("sal.h", include_str!("include/sal.h")),
    ("vcruntime.h", include_str!("include/vcruntime.h")),
    ("x86intrin.h", include_str!("include/x86intrin.h")),
    ("xmmintrin.h", include_str!("include/x86intrin.h")),
    ("emmintrin.h", include_str!("include/x86intrin.h")),
    ("immintrin.h", include_str!("include/x86intrin.h")),
    ("intrin.h", include_str!("include/x86intrin.h")),
];

const BUILTIN_DIR: &str = "<builtin>";
const FALLBACK_DIR: &str = "<fallback>";

/// The search order.
#[derive(Default, Clone, Debug)]
pub struct Search {
    /// `-I`, searched first.
    pub user: Vec<String>,
    /// The target's system directories, searched after the builtin headers.
    pub system: Vec<String>,
    /// Search them before the builtin headers: MSVC's headers and the Windows SDK bring their own `stddef.h`
    /// and the rest, which differ from GCC's (`max_align_t` is a `double` there).
    pub system_first: bool,
}

/// A header that was found.
#[derive(Debug)]
pub struct Found {
    pub path: String,
    /// Its place in the search order, unless it was found beside the including file.
    pub index: Option<usize>,
}

impl Search {
    fn dirs(&self) -> impl Iterator<Item = &str> {
        let user = self.user.iter().map(String::as_str);
        let system = self.system.iter().map(String::as_str);
        let (before, after) = if self.system_first {
            (None, Some(BUILTIN_DIR))
        } else {
            (Some(BUILTIN_DIR), None)
        };
        user.chain(before)
            .chain(system)
            .chain(after)
            .chain([FALLBACK_DIR])
    }

    /// Looks for `header`. `beside` is the including file, tried first for the quoted form; `after` is where
    /// the including file was found, for `#include_next`.
    pub fn find(
        &self,
        header: &str,
        angle: bool,
        beside: Option<&str>,
        after: Option<usize>,
    ) -> Option<Found> {
        if Path::new(header).is_absolute() {
            return Path::new(header).is_file().then(|| Found {
                path: header.to_string(),
                index: None,
            });
        }
        if !angle && after.is_none() {
            if let Some(dir) = beside
                .filter(|b| !b.starts_with('<'))
                .and_then(|b| Path::new(b).parent())
            {
                let path = dir.join(header);
                if path.is_file() {
                    return Some(Found {
                        path: path.to_string_lossy().into_owned(),
                        index: None,
                    });
                }
            }
        }
        let skip = after.map_or(0, |i| i + 1);
        for (index, dir) in self.dirs().enumerate().skip(skip) {
            let path = format!("{dir}/{header}");
            let exists = if dir == BUILTIN_DIR {
                BUILTIN.iter().any(|(n, _)| *n == header)
            } else if dir == FALLBACK_DIR {
                FALLBACK.iter().any(|(n, _)| *n == header)
            } else {
                Path::new(&path).is_file()
            };
            if exists {
                return Some(Found {
                    path,
                    index: Some(index),
                });
            }
        }
        None
    }

    pub fn read(&self, found: &Found) -> Result<String, String> {
        if let Some(name) = found.path.strip_prefix("<builtin>/") {
            let text = BUILTIN
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, t)| t.to_string());
            return text.ok_or_else(|| format!("no builtin header `{name}`"));
        }
        if let Some(name) = found.path.strip_prefix("<fallback>/") {
            let text = FALLBACK
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, t)| t.to_string());
            return text.ok_or_else(|| format!("no builtin header `{name}`"));
        }
        std::fs::read(&found.path)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
            .map_err(|e| format!("cannot read {}: {e}", found.path))
    }
}
