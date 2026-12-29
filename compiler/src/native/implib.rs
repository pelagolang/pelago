//! The Windows import library of a DLL (`calc.lib` beside `calc.dll`), which Microsoft's linker asks for where
//! MinGW's takes the DLL itself. It is an archive of three small objects that make up the DLL's entry in a program's
//! import directory and one short record per exported function, behind two indexes of the names each member gives.

/// The machine numbers of COFF.
pub const MACHINE_X86_64: u16 = 0x8664;
pub const MACHINE_ARM64: u16 = 0xAA64;

struct Member {
    data: Vec<u8>,
    /// The names the archive's index lists for this member.
    names: Vec<String>,
}

/// The import library of the DLL file `dll` with the functions `exports`.
pub fn import_library(dll: &str, exports: &[&str], machine: u16) -> Vec<u8> {
    let stem = dll.strip_suffix(".dll").unwrap_or(dll);
    let descriptor = format!("__IMPORT_DESCRIPTOR_{stem}");
    let null_descriptor = "__NULL_IMPORT_DESCRIPTOR".to_string();
    let null_thunk = format!("\u{7f}{stem}_NULL_THUNK_DATA");
    let mut members = vec![
        Member {
            data: descriptor_object(dll, &descriptor, &null_descriptor, &null_thunk, machine),
            names: vec![descriptor],
        },
        Member {
            data: object(
                machine,
                &[(b".idata$3", vec![0; 20], Vec::new(), DATA | ALIGN_4)],
                &[(&null_descriptor, 0, 1, EXTERNAL)],
            ),
            names: vec![null_descriptor],
        },
        Member {
            data: object(
                machine,
                &[
                    (b".idata$5", vec![0; 8], Vec::new(), DATA | ALIGN_8),
                    (b".idata$4", vec![0; 8], Vec::new(), DATA | ALIGN_8),
                ],
                &[(&null_thunk, 0, 1, EXTERNAL)],
            ),
            names: vec![null_thunk],
        },
    ];
    for symbol in exports {
        members.push(Member {
            data: short_import(dll, symbol, machine),
            names: vec![format!("__imp_{symbol}"), (*symbol).to_string()],
        });
    }
    archive(dll, &members)
}

/// Read and write initialised data.
const DATA: u32 = 0xC000_0040;
const ALIGN_2: u32 = 0x0020_0000;
const ALIGN_4: u32 = 0x0030_0000;
const ALIGN_8: u32 = 0x0040_0000;
const EXTERNAL: u8 = 2;
const STATIC: u8 = 3;
const SECTION: u8 = 104;

/// Name, bytes, relocations (offset and symbol number), flags.
type Section<'a> = (&'a [u8; 8], Vec<u8>, Vec<(u32, u32)>, u32);
/// Name, value, section number (0: not defined here), storage class.
type Symbol<'a> = (&'a str, u32, u16, u8);

fn object(machine: u16, sections: &[Section], symbols: &[Symbol]) -> Vec<u8> {
    // The relocation that writes a 32-bit address relative to the image.
    let relative: u16 = if machine == MACHINE_ARM64 { 2 } else { 3 };
    let mut at = 20 + 40 * sections.len() as u32;
    let mut headers = Vec::new();
    let mut bodies = Vec::new();
    for (name, data, relocations, flags) in sections {
        headers.extend_from_slice(*name);
        headers.extend([0; 8]); // virtual size and address
        headers.extend((data.len() as u32).to_le_bytes());
        headers.extend(at.to_le_bytes());
        at += data.len() as u32;
        let count = relocations.len() as u16;
        headers.extend(if count == 0 { 0 } else { at }.to_le_bytes());
        at += 10 * u32::from(count);
        headers.extend([0; 4]); // line numbers
        headers.extend(count.to_le_bytes());
        headers.extend([0; 2]);
        headers.extend(flags.to_le_bytes());
        bodies.extend_from_slice(data);
        for (offset, symbol) in relocations {
            bodies.extend(offset.to_le_bytes());
            bodies.extend(symbol.to_le_bytes());
            bodies.extend(relative.to_le_bytes());
        }
    }
    let mut out = Vec::new();
    out.extend(machine.to_le_bytes());
    out.extend((sections.len() as u16).to_le_bytes());
    out.extend([0; 4]); // time
    out.extend(at.to_le_bytes());
    out.extend((symbols.len() as u32).to_le_bytes());
    out.extend([0; 4]); // no optional header, no flags
    out.extend(headers);
    out.extend(bodies);
    // Names longer than eight bytes go into the string table, which starts with its own length.
    let mut strings = vec![0; 4];
    for (name, value, section, class) in symbols {
        if name.len() <= 8 {
            let mut short = [0; 8];
            short[..name.len()].copy_from_slice(name.as_bytes());
            out.extend(short);
        } else {
            out.extend([0; 4]);
            out.extend((strings.len() as u32).to_le_bytes());
            strings.extend_from_slice(name.as_bytes());
            strings.push(0);
        }
        out.extend(value.to_le_bytes());
        out.extend(section.to_le_bytes());
        out.extend([0; 2]); // type
        out.push(*class);
        out.push(0); // auxiliary records
    }
    let length = (strings.len() as u32).to_le_bytes();
    strings[..4].copy_from_slice(&length);
    out.extend(strings);
    out
}

/// The DLL's `IMAGE_IMPORT_DESCRIPTOR`: where its lookup table, name and address table are.
fn descriptor_object(
    dll: &str,
    descriptor: &str,
    null_descriptor: &str,
    null_thunk: &str,
    machine: u16,
) -> Vec<u8> {
    let mut name = dll.as_bytes().to_vec();
    name.push(0);
    if !name.len().is_multiple_of(2) {
        name.push(0);
    }
    // The fields at 0, 12 and 16 take the symbols numbered 3, 2 and 4 below.
    let relocations = vec![(12, 2), (0, 3), (16, 4)];
    object(
        machine,
        &[
            (b".idata$2", vec![0; 20], relocations, DATA | ALIGN_4),
            (b".idata$6", name, Vec::new(), DATA | ALIGN_2),
        ],
        &[
            (descriptor, 0, 1, EXTERNAL),
            (".idata$2", DATA, 1, SECTION),
            (".idata$6", 0, 2, STATIC),
            (".idata$4", DATA, 0, SECTION),
            (".idata$5", DATA, 0, SECTION),
            (null_descriptor, 0, 0, EXTERNAL),
            (null_thunk, 0, 0, EXTERNAL),
        ],
    )
}

/// The record the linker turns into the entry and the jump stub of one function.
fn short_import(dll: &str, symbol: &str, machine: u16) -> Vec<u8> {
    let mut out = vec![0, 0, 0xFF, 0xFF, 0, 0];
    out.extend(machine.to_le_bytes());
    out.extend([0; 4]); // time
    out.extend(((symbol.len() + dll.len() + 2) as u32).to_le_bytes());
    out.extend([0; 2]); // hint
    out.extend(4u16.to_le_bytes()); // code, imported by its name
    for text in [symbol, dll] {
        out.extend_from_slice(text.as_bytes());
        out.push(0);
    }
    out
}

fn header(out: &mut Vec<u8>, name: &str, size: usize) {
    let text = format!("{name:<16}{:<12}{:<6}{:<6}{:<8}{size:<10}`\n", 0, 0, 0, 644);
    out.extend_from_slice(text.as_bytes());
}

fn archive(dll: &str, members: &[Member]) -> Vec<u8> {
    // Every name with the number of its member (counted from 1), sorted as the second index wants them.
    let mut names: Vec<(&str, u16)> = members
        .iter()
        .enumerate()
        .flat_map(|(i, m)| m.names.iter().map(move |n| (n.as_str(), i as u16 + 1)))
        .collect();
    let text: usize = names.iter().map(|n| n.0.len() + 1).sum();
    let first = 4 + 4 * names.len() + text;
    let second = 4 + 4 * members.len() + 4 + 2 * names.len() + text;
    // A member name of more than fifteen bytes is kept in a table of its own.
    let (name_field, long) = if dll.len() > 15 {
        ("/0".to_string(), format!("{dll}\0"))
    } else {
        (format!("{dll}/"), String::new())
    };
    let padded = |n: usize| 60 + n + n % 2;
    let mut at = 8 + padded(first) + padded(second);
    if !long.is_empty() {
        at += padded(long.len());
    }
    let offsets: Vec<u32> = members
        .iter()
        .map(|m| {
            let here = at as u32;
            at += padded(m.data.len());
            here
        })
        .collect();

    let mut out = b"!<arch>\n".to_vec();
    let mut add = |name: &str, data: &[u8]| {
        header(&mut out, name, data.len());
        out.extend_from_slice(data);
        if !data.len().is_multiple_of(2) {
            out.push(b'\n');
        }
    };
    let strings = |names: &[(&str, u16)], to: &mut Vec<u8>| {
        for (n, _) in names {
            to.extend_from_slice(n.as_bytes());
            to.push(0);
        }
    };
    // The first index is in member order and big-endian.
    let mut index = (names.len() as u32).to_be_bytes().to_vec();
    for (_, member) in &names {
        index.extend(offsets[usize::from(*member) - 1].to_be_bytes());
    }
    strings(&names, &mut index);
    add("/", &index);
    names.sort_unstable();
    let mut index = (members.len() as u32).to_le_bytes().to_vec();
    for o in &offsets {
        index.extend(o.to_le_bytes());
    }
    index.extend((names.len() as u32).to_le_bytes());
    for (_, member) in &names {
        index.extend(member.to_le_bytes());
    }
    strings(&names, &mut index);
    add("/", &index);
    if !long.is_empty() {
        add("//", long.as_bytes());
    }
    for m in members {
        add(&name_field, &m.data);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both indexes lead to the header of a member, the DLL's name long or short.
    #[test]
    fn the_indexes_point_at_the_members() {
        for dll in ["calc.dll", "a_library_with_a_long_name.dll"] {
            let lib = import_library(dll, &["one", "two"], MACHINE_X86_64);
            assert!(lib.starts_with(b"!<arch>\n/ "));
            let word = |at: usize| u32::from_be_bytes(lib[at..at + 4].try_into().unwrap()) as usize;
            // The first index starts after the archive's magic and its own header.
            let count = word(68);
            // Three objects for the DLL with a name each, and two names for each function.
            assert_eq!(count, 7);
            for k in 0..count {
                let at = word(72 + 4 * k);
                assert_eq!(&lib[at + 58..at + 60], b"`\n", "{dll} name {k}");
            }
        }
    }
}
