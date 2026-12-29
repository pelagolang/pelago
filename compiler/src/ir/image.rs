//! A whole program's IR as bytes, for an executable built with `build --jit`: the functions (as in
//! [`super::pmir`]), the static data, the file names and the table of source locations.
//!
//! The bytes start with a magic number and [`FORMAT`], a number worked out from the sources that define the
//! IR and this form of it, so a runner refuses a program made for a different IR instead of misreading it,
//! and end with a checksum. Reading never panics: anything else than what [`write`] made is an error.
//!
//! Foreign functions and `@export`s are not kept; [`write`] refuses a program that has any.

use super::pmir::{self, Spans};
use super::{Module, Op};
use crate::span::Span;

const MAGIC: &[u8; 4] = b"PLIR";

const fn fnv(mut h: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        // A checkout with other line endings is the same source.
        if bytes[i] != b'\r' {
            h = (h ^ bytes[i] as u64).wrapping_mul(0x100_0000_01b3);
        }
        i += 1;
    }
    h
}

const START: u64 = 0xcbf2_9ce4_8422_2325;

/// Changes whenever the IR or its byte form does.
const FORMAT: u64 = fnv(
    fnv(
        fnv(START, include_bytes!("mod.rs")),
        include_bytes!("pmir.rs"),
    ),
    include_bytes!("image.rs"),
);

fn put(out: &mut Vec<u8>, v: u64) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put(out, b.len() as u64);
    out.extend_from_slice(b);
}

struct Read<'a>(&'a [u8]);

impl<'a> Read<'a> {
    fn num(&mut self) -> Option<u64> {
        let (head, rest) = self.0.split_first_chunk::<8>()?;
        self.0 = rest;
        Some(u64::from_le_bytes(*head))
    }

    /// A count of things that take at least `each` bytes: never more than what is left could hold.
    fn count(&mut self, each: usize) -> Option<usize> {
        let n = usize::try_from(self.num()?).ok()?;
        (n <= self.0.len() / each).then_some(n)
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.count(1)?;
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }
}

pub fn write(m: &Module) -> Result<Vec<u8>, String> {
    let foreign = m
        .funcs
        .iter()
        .flat_map(|f| &f.insts)
        .any(|i| matches!(i.op, Op::CallForeign(..) | Op::ForeignAddr(_)));
    if foreign || !m.exports.is_empty() {
        return Err("it uses foreign functions or `@export`".to_string());
    }
    let mut spans = Spans::empty();
    let funcs: Vec<Vec<u8>> = m
        .funcs
        .iter()
        .map(|f| pmir::write_with(f, &mut spans))
        .collect();
    let mut out = MAGIC.to_vec();
    put(&mut out, FORMAT);
    put(&mut out, spans.list().len() as u64);
    for s in spans.list() {
        put(&mut out, u64::from(s.start) | u64::from(s.end) << 32);
    }
    put(&mut out, m.files.len() as u64);
    m.files
        .iter()
        .for_each(|f| put_bytes(&mut out, f.as_bytes()));
    put(&mut out, m.data.len() as u64);
    m.data.iter().for_each(|d| put_bytes(&mut out, d));
    put(&mut out, m.words.map_or(0, |w| u64::from(w) + 1));
    put(&mut out, funcs.len() as u64);
    funcs.iter().for_each(|f| put_bytes(&mut out, f));
    let sum = fnv_all(&out);
    put(&mut out, sum);
    Ok(out)
}

/// The checksum of the whole program: every byte counts (unlike in [`FORMAT`]).
pub(crate) fn fnv_all(bytes: &[u8]) -> u64 {
    bytes.iter().fold(START, |h, &b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

pub fn read(bytes: &[u8]) -> Result<Module, String> {
    const DAMAGED: &str = "the program in this executable is damaged";
    let (body, sum) = bytes.split_last_chunk::<8>().ok_or(DAMAGED)?;
    if fnv_all(body) != u64::from_le_bytes(*sum) {
        return Err(DAMAGED.to_string());
    }
    let mut r = Read(body.strip_prefix(MAGIC).ok_or(DAMAGED)?);
    if r.num() != Some(FORMAT) {
        return Err("the program in this executable was made by another version of pelago".into());
    }
    body_of(r).ok_or_else(|| DAMAGED.to_string())
}

fn body_of(mut r: Read) -> Option<Module> {
    let mut list = Vec::new();
    for _ in 0..r.count(8)? {
        let v = r.num()?;
        list.push(Span::new(v as u32, (v >> 32) as u32));
    }
    let spans = Spans::from_list(list);
    let mut files = Vec::new();
    for _ in 0..r.count(8)? {
        files.push(String::from_utf8(r.bytes()?.to_vec()).ok()?);
    }
    let mut data = Vec::new();
    for _ in 0..r.count(8)? {
        data.push(r.bytes()?.to_vec());
    }
    let words = r.num()?.checked_sub(1).map(|w| w as u32);
    let mut funcs = Vec::new();
    for _ in 0..r.count(8)? {
        funcs.push(pmir::read(r.bytes()?, &spans)?);
    }
    r.0.is_empty().then_some(Module {
        funcs,
        data,
        words,
        files,
        ..Module::default()
    })
}
