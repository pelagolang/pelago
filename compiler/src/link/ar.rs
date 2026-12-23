//! `ar` archives: the common form with GNU long names, the BSD form (macOS) and the Windows one. The
//! symbol index is not read; the linker reads the members' own symbol tables.

use super::Bytes;

const MAGIC: &[u8] = b"!<arch>\n";
const HEADER: u64 = 60;

pub fn is_archive(data: &[u8]) -> bool {
    data.starts_with(MAGIC) || data.starts_with(b"!<thin>\n")
}

/// The object members, as (name, bytes).
pub fn members(data: &[u8]) -> Result<Vec<(String, &[u8])>, String> {
    if !data.starts_with(MAGIC) {
        return Err("thin archives are not supported".to_string());
    }
    let b = Bytes(data);
    let mut out = Vec::new();
    let mut long: &[u8] = &[];
    let mut at = MAGIC.len() as u64;
    while at + HEADER <= data.len() as u64 {
        let h = b.get(at, HEADER)?;
        let field =
            |r: std::ops::Range<usize>| String::from_utf8_lossy(&h[r]).trim_end().to_string();
        let size: u64 = field(48..58)
            .parse()
            .map_err(|_| "a damaged archive header".to_string())?;
        let mut body = b.get(at + HEADER, size)?;
        at += HEADER + size + (size & 1);
        let raw = field(0..16);
        let name = if raw == "/" || raw == "/SYM64/" {
            continue;
        } else if raw == "//" {
            long = body;
            continue;
        } else if let Some(n) = raw.strip_prefix("#1/") {
            // BSD: the name is the first `n` bytes of the member.
            let n: usize = n.parse().map_err(|_| "a damaged member name".to_string())?;
            if n > body.len() {
                return Err("a damaged member name".to_string());
            }
            let (name, rest) = body.split_at(n);
            body = rest;
            String::from_utf8_lossy(name)
                .trim_end_matches('\0')
                .to_string()
        } else if let Some(off) = raw.strip_prefix('/') {
            let off: usize = off
                .parse()
                .map_err(|_| "a damaged member name".to_string())?;
            let rest = long.get(off..).ok_or("a damaged member name")?;
            let end = rest
                .iter()
                .position(|&c| c == b'\n' || c == 0)
                .unwrap_or(rest.len());
            String::from_utf8_lossy(&rest[..end])
                .trim_end_matches('/')
                .to_string()
        } else {
            raw.trim_end_matches('/').to_string()
        };
        if name.starts_with("__.SYMDEF") {
            continue;
        }
        out.push((name, body));
    }
    Ok(out)
}
