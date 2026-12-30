//! What headers are told about the machine: the predefined macros and system directories of each target.

/// An operating system and processor pelbind can generate for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Target {
    pub os: Os,
    pub arch: Arch,
    /// Windows with MinGW-w64's headers, which expect a GNU compiler.
    pub gnu: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Os {
    Linux,
    Windows,
    MacOs,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arch {
    X86_64,
    Aarch64,
}

impl Target {
    pub fn host() -> Target {
        let os = if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::MacOs
        } else {
            Os::Linux
        };
        let arch = if cfg!(target_arch = "aarch64") {
            Arch::Aarch64
        } else {
            Arch::X86_64
        };
        Target {
            os,
            arch,
            gnu: false,
        }
    }

    /// The system include directories under `sysroot` (empty for the running system).
    pub fn system_dirs(self, sysroot: &str) -> Vec<String> {
        let root = sysroot.trim_end_matches('/');
        match self.os {
            Os::Linux => {
                let triple = match self.arch {
                    Arch::X86_64 => "x86_64-linux-gnu",
                    Arch::Aarch64 => "aarch64-linux-gnu",
                };
                vec![
                    format!("{root}/usr/local/include"),
                    format!("{root}/usr/include/{triple}"),
                    format!("{root}/usr/include"),
                ]
            }
            Os::MacOs => {
                let sdk = if root.is_empty() {
                    "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk"
                } else {
                    root
                };
                vec![format!("{sdk}/usr/include")]
            }
            Os::Windows if self.gnu => vec![format!("{root}/include")],
            Os::Windows => windows_dirs(root, std::env::var("INCLUDE").ok().as_deref()),
        }
    }

    /// Whether `sysroot` holds MinGW-w64's headers.
    pub fn is_mingw(sysroot: &str) -> bool {
        std::path::Path::new(&format!(
            "{}/include/_mingw.h",
            sysroot.trim_end_matches('/')
        ))
        .is_file()
    }

    /// The `#define` lines a compiler for this target starts with.
    pub fn predefined(self) -> String {
        let mut d: Vec<(&str, &str)> = vec![
            ("__STDC_VERSION__", "201710L"),
            ("__STDC_HOSTED__", "1"),
            ("__STDC_UTF_16__", "1"),
            ("__STDC_UTF_32__", "1"),
            ("__CHAR_BIT__", "8"),
            (
                "__USER_LABEL_PREFIX__",
                if self.os == Os::MacOs { "_" } else { "" },
            ),
            ("__SCHAR_MAX__", "0x7f"),
            ("__SHRT_MAX__", "0x7fff"),
            ("__INT_MAX__", "0x7fffffff"),
            ("__LONG_LONG_MAX__", "0x7fffffffffffffffLL"),
            ("__ORDER_LITTLE_ENDIAN__", "1234"),
            ("__ORDER_BIG_ENDIAN__", "4321"),
            ("__BYTE_ORDER__", "__ORDER_LITTLE_ENDIAN__"),
            ("__SIZEOF_SHORT__", "2"),
            ("__SIZEOF_INT__", "4"),
            ("__SIZEOF_LONG_LONG__", "8"),
            ("__SIZEOF_POINTER__", "8"),
            ("__SIZEOF_SIZE_T__", "8"),
            ("__SIZEOF_PTRDIFF_T__", "8"),
            ("__SIZEOF_FLOAT__", "4"),
            ("__SIZEOF_DOUBLE__", "8"),
            ("__INT8_TYPE__", "signed char"),
            ("__INT16_TYPE__", "short int"),
            ("__INT32_TYPE__", "int"),
            ("__UINT8_TYPE__", "unsigned char"),
            ("__UINT16_TYPE__", "short unsigned int"),
            ("__UINT32_TYPE__", "unsigned int"),
        ];
        // MSVC leaves `__STDC__` out, and the SDK's headers name their anonymous unions by whether it is there.
        if self.os != Os::Windows || self.gnu {
            d.push(("__STDC__", "1"));
        }
        if self.os == Os::Windows && self.gnu {
            d.extend([
                ("__GNUC__", "12"),
                ("__GNUC_MINOR__", "2"),
                ("__GNUC_PATCHLEVEL__", "0"),
                ("__GNUC_STDC_INLINE__", "1"),
                ("__MINGW32__", "1"),
                ("__MINGW64__", "1"),
                ("__WIN32__", "1"),
                ("__SEH__", "1"),
                ("__MSVCRT__", "1"),
                ("__SIZEOF_INT128__", "16"),
                ("__x86_64__", "1"),
                ("__x86_64", "1"),
                ("__amd64__", "1"),
                ("__SSE__", "1"),
                ("__SSE2__", "1"),
            ]);
        }
        // Darwin is not ELF, does not call itself Unix, and spells the 64-bit types `long long`.
        let wide = if self.os == Os::MacOs {
            ("long long int", "long long unsigned int")
        } else {
            ("long int", "long unsigned int")
        };
        match self.os {
            Os::Linux | Os::MacOs => d.extend([
                ("__GNUC__", "12"),
                ("__GNUC_MINOR__", "2"),
                ("__GNUC_PATCHLEVEL__", "0"),
                ("__GNUC_STDC_INLINE__", "1"),
                ("__LP64__", "1"),
                ("_LP64", "1"),
                ("__LONG_MAX__", "0x7fffffffffffffffL"),
                ("__SIZEOF_LONG__", "8"),
                ("__SIZEOF_WCHAR_T__", "4"),
                ("__SIZEOF_INT128__", "16"),
                ("__SIZE_TYPE__", "long unsigned int"),
                ("__PTRDIFF_TYPE__", "long int"),
                ("__WINT_TYPE__", "unsigned int"),
                ("__INT64_TYPE__", wide.0),
                ("__UINT64_TYPE__", wide.1),
                ("__INTPTR_TYPE__", "long int"),
                ("__UINTPTR_TYPE__", "long unsigned int"),
                ("__INTMAX_TYPE__", "long int"),
                ("__UINTMAX_TYPE__", "long unsigned int"),
            ]),
            Os::Windows => d.extend([
                ("_WIN32", "1"),
                ("_WIN64", "1"),
                ("__LONG_MAX__", "0x7fffffffL"),
                ("__SIZEOF_LONG__", "4"),
                ("__SIZEOF_WCHAR_T__", "2"),
                ("__SIZE_TYPE__", "long long unsigned int"),
                ("__PTRDIFF_TYPE__", "long long int"),
                ("__WCHAR_TYPE__", "short unsigned int"),
                ("__WINT_TYPE__", "short unsigned int"),
                ("__INT64_TYPE__", "long long int"),
                ("__UINT64_TYPE__", "long long unsigned int"),
                ("__INTPTR_TYPE__", "long long int"),
                ("__UINTPTR_TYPE__", "long long unsigned int"),
                ("__INTMAX_TYPE__", "long long int"),
                ("__UINTMAX_TYPE__", "long long unsigned int"),
            ]),
        }
        match (self.os, self.arch) {
            (Os::Linux, _) => d.extend([
                ("__linux__", "1"),
                ("__linux", "1"),
                ("__gnu_linux__", "1"),
                ("__ELF__", "1"),
                ("__unix__", "1"),
                ("__unix", "1"),
            ]),
            (Os::MacOs, arch) => {
                d.extend([
                    ("__APPLE__", "1"),
                    ("__MACH__", "1"),
                    ("__LITTLE_ENDIAN__", "1"),
                    // The oldest release Apple silicon runs; the SDK's availability marks read it.
                    ("__ENVIRONMENT_MAC_OS_X_VERSION_MIN_REQUIRED__", "110000"),
                ]);
                // Apple's headers know the architecture by this name.
                if arch == Arch::Aarch64 {
                    d.extend([("__arm64__", "1"), ("__arm64", "1")]);
                }
            }
            (Os::Windows, _) if self.gnu => {}
            (Os::Windows, Arch::X86_64) => d.extend([("_M_X64", "100"), ("_M_AMD64", "100")]),
            (Os::Windows, Arch::Aarch64) => d.push(("_M_ARM64", "1")),
        }
        if self.os == Os::Windows && !self.gnu {
            d.extend([
                ("_MSC_VER", "1939"),
                ("_MSC_FULL_VER", "193933519"),
                ("_MSC_EXTENSIONS", "1"),
                ("_INTEGRAL_MAX_BITS", "64"),
            ]);
        }
        match (self.os, self.arch) {
            (Os::Windows, _) => {}
            (_, Arch::X86_64) => d.extend([
                ("__x86_64__", "1"),
                ("__x86_64", "1"),
                ("__amd64__", "1"),
                ("__amd64", "1"),
                ("__SSE__", "1"),
                ("__SSE2__", "1"),
                ("__WCHAR_TYPE__", "int"),
            ]),
            (os, Arch::Aarch64) => {
                d.extend([
                    ("__aarch64__", "1"),
                    ("__ARM_NEON", "1"),
                    ("__ARM_ARCH", "8"),
                ]);
                d.push((
                    "__WCHAR_TYPE__",
                    if os == Os::MacOs {
                        "int"
                    } else {
                        "unsigned int"
                    },
                ));
            }
        }
        d.iter()
            .map(|(n, v)| format!("#define {n} {v}\n"))
            .collect()
    }
}

/// The newest version directory under `dir`, by the numbers in its name.
fn newest(dir: &str) -> Option<String> {
    let versions = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok()?.file_name().into_string().ok());
    let key = |v: &String| {
        v.split('.')
            .map(|n| n.parse::<u64>().unwrap_or(0))
            .collect::<Vec<_>>()
    };
    versions.max_by_key(key).map(|v| format!("{dir}/{v}"))
}

/// MSVC's and the Windows SDK's include directories: what a developer prompt set in `INCLUDE`, else the newest
/// installed under the usual places, or under `sysroot` when one is given.
fn windows_dirs(sysroot: &str, include: Option<&str>) -> Vec<String> {
    if sysroot.is_empty() {
        if let Some(list) = include.filter(|l| !l.is_empty()) {
            return list
                .split(';')
                .filter(|d| !d.is_empty())
                .map(str::to_string)
                .collect();
        }
    }
    let roots: Vec<String> = if sysroot.is_empty() {
        vec!["C:/Program Files (x86)".into(), "C:/Program Files".into()]
    } else {
        vec![sysroot.to_string()]
    };
    let mut dirs = Vec::new();
    // MSVC first: its `vcruntime.h` and `sal.h` are the real ones.
    let msvc = roots.iter().find_map(|r| {
        ["2022", "2019", "18", "17"].iter().find_map(|year| {
            ["Enterprise", "Professional", "Community", "BuildTools"]
                .iter()
                .find_map(|edition| {
                    newest(&format!(
                        "{r}/Microsoft Visual Studio/{year}/{edition}/VC/Tools/MSVC"
                    ))
                })
        })
    });
    dirs.extend(msvc.map(|m| format!("{m}/include")));
    if let Some(sdk) = roots
        .iter()
        .find_map(|r| newest(&format!("{r}/Windows Kits/10/Include")))
    {
        dirs.extend(
            ["ucrt", "shared", "um", "winrt"]
                .iter()
                .map(|d| format!("{sdk}/{d}")),
        );
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apple_silicon_is_named_as_apple_headers_ask() {
        let mac = Target {
            os: Os::MacOs,
            arch: Arch::Aarch64,
            gnu: false,
        }
        .predefined();
        assert!(mac.contains("#define __arm64__ 1") && mac.contains("#define __APPLE__ 1"));
        assert!(!mac.contains("__ELF__"));
        let linux = Target {
            os: Os::Linux,
            arch: Arch::Aarch64,
            gnu: false,
        }
        .predefined();
        assert!(linux.contains("#define __ELF__ 1") && !linux.contains("__arm64__"));
    }
}
