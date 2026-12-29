//! Puts the linked C code and data ([`crate::link`]) into the program's blobs, and relocates them once the
//! writer of the executable has decided the addresses.

use super::elf::Blob;
use super::x86::SectAddrs;
use super::{pe, Os};
use crate::link::{Area, Linked};

pub struct Placed<'l> {
    l: &'l Linked,
    /// Where the room for each area starts in the program's blob (the zeroed one: in the data blob's terms).
    at: [usize; 4],
}

impl<'l> Placed<'l> {
    /// Makes room for the constants and data, with spare bytes to align them when the base is known.
    pub fn new(l: &'l Linked, ro: &mut Blob, data: &mut Blob) -> Placed<'l> {
        let room = |b: &mut Blob, a: Area| {
            b.add_zero(l.blobs[a as usize].len() + l.align[a as usize] as usize, 16) as usize
        };
        let at = [0, room(ro, Area::Rodata), room(data, Area::Data), 0];
        Placed { l, at }
    }

    /// The zeroed part follows the data blob and the program's own `bss` bytes; gives the new total.
    pub fn zeroed(&mut self, data_len: usize, bss: usize) -> usize {
        self.at[3] = data_len + bss;
        bss + (self.l.bss + self.l.align[3]) as usize
    }

    /// Appends the linked code. The code section starts on a boundary of at least 256 bytes.
    pub fn code(&mut self, code: &mut Vec<u8>) -> Result<(), String> {
        let align = self.l.align[0] as usize;
        if align > 256 || self.l.align[1..].iter().any(|&a| a > 4096) {
            return Err("a linked object asks for an alignment that is not supported".to_string());
        }
        code.resize(code.len().div_ceil(align) * align, 0);
        self.at[0] = code.len();
        code.extend_from_slice(&self.l.blobs[0]);
        Ok(())
    }

    /// The offset in the code of each foreign function that is linked in.
    pub fn entries(&self) -> Vec<Option<usize>> {
        self.l
            .entry
            .iter()
            .map(|e| e.map(|off| self.at[0] + off as usize))
            .collect()
    }

    /// Whether an address in the linked parts cannot be adjusted when the program moves.
    pub fn needs_fixed_address(&self) -> bool {
        self.l.position_dependent().is_some()
    }

    /// Offsets in the data blob of the absolute addresses, for the systems that move a program (where the data
    /// starts on a page, so nothing has to shift).
    pub fn rebases(&self) -> Vec<u32> {
        let at = self.at[2].next_multiple_of(self.l.align[2] as usize);
        self.l
            .rebases()
            .iter()
            .map(|&o| (at + o as usize) as u32)
            .collect()
    }

    pub fn apply(
        &self,
        addrs: SectAddrs,
        os: Os,
        slots: &[u32],
        code: &mut [u8],
        ro: &mut Blob,
        data: &mut Blob,
    ) -> Result<(), String> {
        // The writer may move the runtime's state out of the front of the data blob: what follows it
        // starts that much lower.
        let data_at = addrs.data - u64::from(addrs.front.0);
        let section = [addrs.text, addrs.rodata, data_at, data_at];
        let base: [u64; 4] = std::array::from_fn(|k| {
            (section[k] + self.at[k] as u64).next_multiple_of(self.l.align[k])
        });
        let from = |k: usize| (base[k] - section[k]) as usize;
        // The room was zeroed; move each blob up to its aligned start.
        for (blob, k) in [(&mut ro.bytes, 1), (&mut data.bytes, 2)] {
            let start = from(k);
            blob[start..start + self.l.blobs[k].len()].copy_from_slice(&self.l.blobs[k]);
        }
        let image_base = match os {
            Os::Windows => pe::IMAGE_BASE,
            Os::Linux | Os::MacOs => 0,
        };
        self.l.apply(
            base,
            image_base,
            |k| addrs.idata + u64::from(slots[k]),
            [
                &mut code[self.at[0]..],
                &mut ro.bytes[from(1)..],
                &mut data.bytes[from(2)..],
            ],
        )
    }
}
