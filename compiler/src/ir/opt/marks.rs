//! A handle from another epoch of an arena is checked by a call, which can return only when some
//! arena is released to a mark. In a program that never releases one, the code after that call is
//! dead: saying so keeps `arena.get` what it was, with a failed check ending in a stop.

use crate::ir::*;

pub fn run(m: &mut Module) {
    let find = |name: &str| m.funcs.iter().position(|f| f.name == name);
    let Some(old) = find("rtArenaOldSlow") else {
        return;
    };
    if find("rtArenaReleaseSlow").is_some() {
        return;
    }
    let old = FuncId(old as u32);
    for f in &mut m.funcs {
        for bi in 0..f.blocks.len() {
            let call = f.blocks[bi]
                .insts
                .iter()
                .position(|&i| matches!(f.insts[i].op, Op::Call(g, _) if g == old));
            if let Some(at) = call {
                f.blocks[bi].insts.truncate(at + 1);
                f.blocks[bi].term = Some(Term::Unreachable);
            }
        }
    }
}
