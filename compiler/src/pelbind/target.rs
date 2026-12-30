//! What headers are told about the machine: the predefined macros and system directories of each target.

/// An operating system and processor pelbind can generate for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Target {
    pub os: Os,
    pub arch: Arch,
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
        Target { os, arch }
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
            // The Windows SDK is found by stage B5.
            Os::Windows => Vec::new(),
        }
    }

    /// The `#define` lines a compiler for this target starts with.
    pub fn predefined(self) -> String {
        let mut d: Vec<(&str, &str)> = vec![
            ("__STDC__", "1"),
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
        match self.os {
            Os::Linux | Os::MacOs => d.extend([
                ("__GNUC__", "12"),
                ("__GNUC_MINOR__", "2"),
                ("__GNUC_PATCHLEVEL__", "0"),
                ("__GNUC_STDC_INLINE__", "1"),
                ("__LP64__", "1"),
                ("_LP64", "1"),
                ("__ELF__", "1"),
                ("__unix__", "1"),
                ("__unix", "1"),
                ("__LONG_MAX__", "0x7fffffffffffffffL"),
                ("__SIZEOF_LONG__", "8"),
                ("__SIZEOF_WCHAR_T__", "4"),
                ("__SIZEOF_INT128__", "16"),
                ("__SIZE_TYPE__", "long unsigned int"),
                ("__PTRDIFF_TYPE__", "long int"),
                ("__WINT_TYPE__", "unsigned int"),
                ("__INT64_TYPE__", "long int"),
                ("__UINT64_TYPE__", "long unsigned int"),
                ("__INTPTR_TYPE__", "long int"),
                ("__UINTPTR_TYPE__", "long unsigned int"),
                ("__INTMAX_TYPE__", "long int"),
                ("__UINTMAX_TYPE__", "long unsigned int"),
            ]),
            Os::Windows => d.extend([
                ("_MSC_VER", "1939"),
                ("_MSC_FULL_VER", "193933519"),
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
            (Os::Linux, _) => {
                d.extend([("__linux__", "1"), ("__linux", "1"), ("__gnu_linux__", "1")])
            }
            (Os::MacOs, _) => d.extend([("__APPLE__", "1"), ("__MACH__", "1")]),
            (Os::Windows, Arch::X86_64) => d.extend([("_M_X64", "100"), ("_M_AMD64", "100")]),
            (Os::Windows, Arch::Aarch64) => d.push(("_M_ARM64", "1")),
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
