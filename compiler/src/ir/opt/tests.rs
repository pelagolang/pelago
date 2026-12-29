//! Tests of the passes on hand-written IR. Every case also runs before and after and compares.

use super::*;
use crate::ir::{run_full, Val};

fn module_of(f: Func) -> Module {
    let mut m = Module::default();
    m.add(f);
    m
}

fn both(m: &Module) -> (Module, Val, Val) {
    let before = run_full(m, "main", &[]);
    let mut o = m.clone();
    optimize(&mut o, Options::default());
    assert!(verify_module(&o).is_empty(), "{}", print_module(&o));
    let after = run_full(&o, "main", &[]);
    assert_eq!(before.result, after.result);
    (
        o,
        before.result.unwrap_or(Val::Unit),
        after.result.unwrap_or(Val::Unit),
    )
}

fn count(f: &Func, pred: impl Fn(&Op) -> bool) -> usize {
    f.blocks
        .iter()
        .flat_map(|b| b.insts.iter())
        .filter(|i| pred(&f.insts[**i].op))
        .count()
}

/// `var t = 0; var i = 0; while i < 10 { t += i; i += 1 } t` with both variables in slots.
fn counting_loop() -> Func {
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let head = f.new_block(&[]);
    let body = f.new_block(&[]);
    let done = f.new_block(&[]);
    let t = f.emit(e, Op::Slot(8, 8), Some(IrTy::Ptr)).unwrap();
    let i = f.emit(e, Op::Slot(8, 8), Some(IrTy::Ptr)).unwrap();
    let zero = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(0)), Some(IrTy::I64))
        .unwrap();
    f.emit(e, Op::Store(t, zero), None);
    f.emit(e, Op::Store(i, zero), None);
    f.terminate(
        e,
        Term::Jump(Target {
            block: head,
            args: vec![],
        }),
    );
    let iv = f
        .emit(head, Op::Load(IrTy::I64, i), Some(IrTy::I64))
        .unwrap();
    let ten = f
        .emit(head, Op::Const(IrTy::I64, Const::Int(10)), Some(IrTy::I64))
        .unwrap();
    let c = f
        .emit(head, Op::Cmp(CmpOp::Lt, iv, ten), Some(IrTy::Bool))
        .unwrap();
    f.terminate(
        head,
        Term::Branch(
            c,
            Target {
                block: body,
                args: vec![],
            },
            Target {
                block: done,
                args: vec![],
            },
        ),
    );
    let tv = f
        .emit(body, Op::Load(IrTy::I64, t), Some(IrTy::I64))
        .unwrap();
    let iv2 = f
        .emit(body, Op::Load(IrTy::I64, i), Some(IrTy::I64))
        .unwrap();
    let sum = f
        .emit(body, Op::Bin(BinOp::Add, tv, iv2), Some(IrTy::I64))
        .unwrap();
    f.emit(body, Op::Store(t, sum), None);
    let one = f
        .emit(body, Op::Const(IrTy::I64, Const::Int(1)), Some(IrTy::I64))
        .unwrap();
    let next = f
        .emit(body, Op::Bin(BinOp::Add, iv2, one), Some(IrTy::I64))
        .unwrap();
    f.emit(body, Op::Store(i, next), None);
    f.terminate(
        body,
        Term::Jump(Target {
            block: head,
            args: vec![],
        }),
    );
    let r = f
        .emit(done, Op::Load(IrTy::I64, t), Some(IrTy::I64))
        .unwrap();
    f.terminate(done, Term::Return(Some(r)));
    f
}

#[test]
fn loop_counters_become_registers() {
    let m = module_of(counting_loop());
    let (o, before, after) = both(&m);
    assert_eq!(before, Val::int(45));
    assert_eq!(after, Val::int(45));
    let f = &o.funcs[0];
    assert_eq!(
        count(f, |op| matches!(
            op,
            Op::Load(..) | Op::Store(..) | Op::Slot(..)
        )),
        0
    );
}

/// An inlined callee's slot sits in its caller's loop, and every turn starts from zero.
#[test]
fn a_slot_in_a_loop_is_zero_on_every_turn() {
    // for i in 0..3 { var s = 0 (the slot); if i == 0 { s = 7 }; t += s }
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let head = f.new_block(&[IrTy::I64, IrTy::I64]);
    let body = f.new_block(&[]);
    let set = f.new_block(&[]);
    let add = f.new_block(&[]);
    let done = f.new_block(&[]);
    let int = |f: &mut Func, b, n| {
        f.emit(b, Op::Const(IrTy::I64, Const::Int(n)), Some(IrTy::I64))
            .unwrap()
    };
    let to = |block, args| Target { block, args };
    let zero = int(&mut f, e, 0);
    f.terminate(e, Term::Jump(to(head, vec![zero, zero])));
    let (i, t) = (f.block_params(head)[0], f.block_params(head)[1]);
    let three = int(&mut f, head, 3);
    let more = f
        .emit(head, Op::Cmp(CmpOp::Lt, i, three), Some(IrTy::Bool))
        .unwrap();
    f.terminate(head, Term::Branch(more, to(body, vec![]), to(done, vec![])));
    let s = f.emit(body, Op::Slot(8, 8), Some(IrTy::Ptr)).unwrap();
    let none = int(&mut f, body, 0);
    let first = f
        .emit(body, Op::Cmp(CmpOp::Eq, i, none), Some(IrTy::Bool))
        .unwrap();
    f.terminate(body, Term::Branch(first, to(set, vec![]), to(add, vec![])));
    let seven = int(&mut f, set, 7);
    f.emit(set, Op::Store(s, seven), None);
    f.terminate(set, Term::Jump(to(add, vec![])));
    let v = f
        .emit(add, Op::Load(IrTy::I64, s), Some(IrTy::I64))
        .unwrap();
    let sum = f
        .emit(add, Op::Bin(BinOp::Add, t, v), Some(IrTy::I64))
        .unwrap();
    let one = int(&mut f, add, 1);
    let next = f
        .emit(add, Op::Bin(BinOp::Add, i, one), Some(IrTy::I64))
        .unwrap();
    f.terminate(add, Term::Jump(to(head, vec![next, sum])));
    f.terminate(done, Term::Return(Some(t)));
    let mut promoted = f.clone();
    assert!(promote::run(&mut promoted));
    let m = module_of(promoted);
    assert!(verify_module(&m).is_empty(), "{}", print_module(&m));
    assert_eq!(run_full(&m, "main", &[]).result.ok(), Some(Val::int(7)));
    let (_, before, after) = both(&module_of(f));
    assert_eq!((before, after), (Val::int(7), Val::int(7)));
}

#[test]
fn a_slot_whose_address_escapes_stays() {
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let s = f.emit(e, Op::Slot(8, 8), Some(IrTy::Ptr)).unwrap();
    let seven = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(7)), Some(IrTy::I64))
        .unwrap();
    f.emit(e, Op::Store(s, seven), None);
    // The address goes to another function.
    let mut g = Func::new("poke", &[IrTy::Ptr], IrTy::Void);
    let ge = g.entry();
    let p = g.block_params(ge)[0];
    let nine = g
        .emit(ge, Op::Const(IrTy::I64, Const::Int(9)), Some(IrTy::I64))
        .unwrap();
    g.emit(ge, Op::Store(p, nine), None);
    g.terminate(ge, Term::Return(None));
    let mut m = Module::default();
    let gid = m.add(g);
    f.emit(e, Op::Call(gid, vec![s]), None);
    let v = f.emit(e, Op::Load(IrTy::I64, s), Some(IrTy::I64)).unwrap();
    f.terminate(e, Term::Return(Some(v)));
    m.add(f);
    let (_, before, after) = both(&m);
    assert_eq!(before, Val::int(9));
    assert_eq!(after, Val::int(9));
}

#[test]
fn a_narrow_load_from_a_wide_store_keeps_the_low_byte() {
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let s = f.emit(e, Op::Slot(8, 8), Some(IrTy::Ptr)).unwrap();
    let c = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(0x0102)), Some(IrTy::I64))
        .unwrap();
    f.emit(e, Op::Store(s, c), None);
    let b = f.emit(e, Op::Load(IrTy::I8, s), Some(IrTy::I8)).unwrap();
    let w = f
        .emit(e, Op::Cast(CastKind::ZExt, b, IrTy::I64), Some(IrTy::I64))
        .unwrap();
    f.terminate(e, Term::Return(Some(w)));
    let (o, before, after) = both(&module_of(f));
    assert_eq!((before, after), (Val::int(2), Val::int(2)));
    assert_eq!(count(&o.funcs[0], |op| matches!(op, Op::Slot(..))), 0);
}

#[test]
fn a_flag_that_is_always_set_disappears() {
    // flag = true; if flag { return 1 } else { return 2 }
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let yes = f.new_block(&[]);
    let no = f.new_block(&[]);
    let flag = f.emit(e, Op::Slot(1, 1), Some(IrTy::Ptr)).unwrap();
    let t = f
        .emit(
            e,
            Op::Const(IrTy::Bool, Const::Bool(true)),
            Some(IrTy::Bool),
        )
        .unwrap();
    f.emit(e, Op::Store(flag, t), None);
    let l = f
        .emit(e, Op::Load(IrTy::Bool, flag), Some(IrTy::Bool))
        .unwrap();
    f.terminate(
        e,
        Term::Branch(
            l,
            Target {
                block: yes,
                args: vec![],
            },
            Target {
                block: no,
                args: vec![],
            },
        ),
    );
    let one = f
        .emit(yes, Op::Const(IrTy::I64, Const::Int(1)), Some(IrTy::I64))
        .unwrap();
    f.terminate(yes, Term::Return(Some(one)));
    let two = f
        .emit(no, Op::Const(IrTy::I64, Const::Int(2)), Some(IrTy::I64))
        .unwrap();
    f.terminate(no, Term::Return(Some(two)));
    let (o, before, after) = both(&module_of(f));
    assert_eq!((before, after), (Val::int(1), Val::int(1)));
    assert_eq!(o.funcs[0].blocks.len(), 1);
}

#[test]
fn a_read_before_a_write_gives_zero() {
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let s = f.emit(e, Op::Slot(8, 8), Some(IrTy::Ptr)).unwrap();
    let v = f.emit(e, Op::Load(IrTy::I64, s), Some(IrTy::I64)).unwrap();
    f.terminate(e, Term::Return(Some(v)));
    let (_, before, after) = both(&module_of(f));
    assert_eq!((before, after), (Val::int(0), Val::int(0)));
}

#[test]
fn small_functions_are_inlined_and_recursive_ones_are_not() {
    // main calls `double` (inlined) and `count` (recursive, stays).
    let mut m = Module::default();
    let mut d = Func::new("double", &[IrTy::I64], IrTy::I64);
    let de = d.entry();
    let x = d.block_params(de)[0];
    let r = d
        .emit(de, Op::Bin(BinOp::Add, x, x), Some(IrTy::I64))
        .unwrap();
    d.terminate(de, Term::Return(Some(r)));
    let did = m.add(d);
    // count(n) = if n == 0 { 0 } else { 1 + count(n - 1) }
    let cid = FuncId(1);
    let mut c = Func::new("count", &[IrTy::I64], IrTy::I64);
    let ce = c.entry();
    let n = c.block_params(ce)[0];
    let base = c.new_block(&[]);
    let step = c.new_block(&[]);
    let z = c
        .emit(ce, Op::Const(IrTy::I64, Const::Int(0)), Some(IrTy::I64))
        .unwrap();
    let is0 = c
        .emit(ce, Op::Cmp(CmpOp::Eq, n, z), Some(IrTy::Bool))
        .unwrap();
    c.terminate(
        ce,
        Term::Branch(
            is0,
            Target {
                block: base,
                args: vec![],
            },
            Target {
                block: step,
                args: vec![],
            },
        ),
    );
    c.terminate(base, Term::Return(Some(z)));
    let one = c
        .emit(step, Op::Const(IrTy::I64, Const::Int(1)), Some(IrTy::I64))
        .unwrap();
    let m1 = c
        .emit(step, Op::Bin(BinOp::Sub, n, one), Some(IrTy::I64))
        .unwrap();
    let rec = c
        .emit(step, Op::Call(cid, vec![m1]), Some(IrTy::I64))
        .unwrap();
    let s = c
        .emit(step, Op::Bin(BinOp::Add, rec, one), Some(IrTy::I64))
        .unwrap();
    c.terminate(step, Term::Return(Some(s)));
    assert_eq!(m.add(c), cid);
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let five = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(5)), Some(IrTy::I64))
        .unwrap();
    let a = f
        .emit(e, Op::Call(did, vec![five]), Some(IrTy::I64))
        .unwrap();
    let b = f.emit(e, Op::Call(cid, vec![a]), Some(IrTy::I64)).unwrap();
    f.terminate(e, Term::Return(Some(b)));
    m.add(f);
    let (o, before, after) = both(&m);
    assert_eq!((before, after), (Val::int(10), Val::int(10)));
    let main = o.funcs.iter().find(|f| f.name == "main").unwrap();
    assert_eq!(
        count(main, |op| matches!(op, Op::Call(c, _) if *c == did)),
        0
    );
    assert_eq!(
        count(main, |op| matches!(op, Op::Call(c, _) if *c == cid)),
        1
    );
}

#[test]
fn a_struct_in_a_slot_is_split_and_promoted() {
    // A slot of two i64 fields written and read through constant offsets.
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let s = f.emit(e, Op::Slot(16, 8), Some(IrTy::Ptr)).unwrap();
    let a = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(3)), Some(IrTy::I64))
        .unwrap();
    let b = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(4)), Some(IrTy::I64))
        .unwrap();
    let eight = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(8)), Some(IrTy::I64))
        .unwrap();
    let p1 = f.emit(e, Op::PtrAdd(s, eight), Some(IrTy::Ptr)).unwrap();
    f.emit(e, Op::Store(s, a), None);
    f.emit(e, Op::Store(p1, b), None);
    let x = f.emit(e, Op::Load(IrTy::I64, s), Some(IrTy::I64)).unwrap();
    let y = f.emit(e, Op::Load(IrTy::I64, p1), Some(IrTy::I64)).unwrap();
    let r = f
        .emit(e, Op::Bin(BinOp::Add, x, y), Some(IrTy::I64))
        .unwrap();
    f.terminate(e, Term::Return(Some(r)));
    let (o, before, after) = both(&module_of(f));
    assert_eq!((before, after), (Val::int(7), Val::int(7)));
    assert_eq!(
        count(&o.funcs[0], |op| matches!(op, Op::Slot(..) | Op::Load(..))),
        0
    );
}

#[test]
fn unreachable_code_and_dead_values_go() {
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let dead = f.new_block(&[]);
    let one = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(1)), Some(IrTy::I64))
        .unwrap();
    f.emit(e, Op::Bin(BinOp::Add, one, one), Some(IrTy::I64));
    f.terminate(e, Term::Return(Some(one)));
    f.terminate(dead, Term::Return(None));
    let mut m = module_of(f);
    optimize(&mut m, Options::default());
    assert_eq!(m.funcs[0].blocks.len(), 1);
    assert_eq!(count(&m.funcs[0], |op| matches!(op, Op::Bin(..))), 0);
}

/// `main` calls `d(x) = x op c` for many dividends and mixes the answers into one value, so before and
/// after can be compared. `d` is not inlined (level 1), so its division stays a real division.
fn division_main(ty: IrTy, op: BinOp, c: i128, xs: &[i128]) -> Module {
    let mut d = Func::new("d", &[ty], ty);
    let e = d.entry();
    let x = d.blocks[0].params[0];
    let cv = d.emit(e, Op::Const(ty, Const::Int(c)), Some(ty)).unwrap();
    let q = d.emit(e, Op::Bin(op, x, cv), Some(ty)).unwrap();
    d.terminate(e, Term::Return(Some(q)));
    let mut m = Module::default();
    let id = m.add(d);
    let mut f = Func::new("main", &[], ty);
    let e = f.entry();
    let mut acc = f.emit(e, Op::Const(ty, Const::Int(0)), Some(ty)).unwrap();
    let three = f.emit(e, Op::Const(ty, Const::Int(3)), Some(ty)).unwrap();
    for &x in xs {
        let xv = f.emit(e, Op::Const(ty, Const::Int(x)), Some(ty)).unwrap();
        let q = f.emit(e, Op::Call(id, vec![xv]), Some(ty)).unwrap();
        let m3 = f
            .emit(e, Op::Bin(BinOp::Mul, acc, three), Some(ty))
            .unwrap();
        acc = f.emit(e, Op::Bin(BinOp::Xor, m3, q), Some(ty)).unwrap();
    }
    f.terminate(e, Term::Return(Some(acc)));
    m.add(f);
    m
}

/// Optimises without inlining and checks that the answer did not change; gives the module.
fn same_answer(m: &Module) -> Module {
    let before = run_full(m, "main", &[]);
    let mut o = m.clone();
    optimize(
        &mut o,
        Options {
            level: 1,
            ..Default::default()
        },
    );
    assert!(verify_module(&o).is_empty(), "{}", print_module(&o));
    let after = run_full(&o, "main", &[]);
    assert_eq!(before.result, after.result);
    o
}

#[test]
fn division_by_powers_of_two_matches_the_interpreter() {
    for (ty, bits) in [(IrTy::I64, 64u32), (IrTy::I32, 32), (IrTy::I8, 8)] {
        let top = (1i128 << (bits - 1)) - 1;
        let xs: Vec<i128> = [
            0,
            1,
            2,
            3,
            5,
            7,
            8,
            9,
            100,
            127,
            top,
            top - 1,
            -1,
            -2,
            -3,
            -5,
            -8,
            -9,
            -100,
            -top,
            -top - 1,
        ]
        .into_iter()
        .filter(|x| *x >= -(1i128 << (bits - 1)) && *x <= top)
        .collect();
        // The first few powers and the last few cover the edges; the middle ones are the same code.
        let edge = |k: &u32| *k < 4 || *k + 4 >= bits;
        for k in (0..bits - 1).filter(edge) {
            for op in [BinOp::Div, BinOp::Rem] {
                let o = same_answer(&division_main(ty, op, 1i128 << k, &xs));
                assert_eq!(
                    count(&o.funcs[0], |o| matches!(
                        o,
                        Op::Bin(BinOp::Div | BinOp::Rem, ..)
                    )),
                    0,
                    "{ty:?} {op:?} 2^{k} still divides"
                );
            }
        }
        // Unsigned, including a divisor with the top bit set.
        let mask = (1u128 << bits) - 1;
        let us: Vec<i128> = xs.iter().map(|x| (*x as u128 & mask) as i128).collect();
        for k in (0..bits).filter(edge) {
            for op in [BinOp::UDiv, BinOp::URem] {
                let o = same_answer(&division_main(ty, op, 1i128 << k, &us));
                assert_eq!(
                    count(&o.funcs[0], |o| matches!(
                        o,
                        Op::Bin(BinOp::UDiv | BinOp::URem, ..)
                    )),
                    0,
                    "{ty:?} {op:?} 2^{k} still divides"
                );
            }
        }
    }
}

#[test]
fn divisors_that_must_still_divide_are_left_alone() {
    for c in [-2i128, -1, 0, 1 << 63] {
        let o = same_answer_or_stop(&division_main(IrTy::I64, BinOp::Div, c, &[7, -7, 100]));
        assert_eq!(
            count(&o.funcs[0], |o| matches!(o, Op::Bin(BinOp::Div, ..))),
            1,
            "c = {c}"
        );
    }
}

#[test]
fn division_by_other_constants_becomes_a_high_multiply() {
    for (ty, bits) in [
        (IrTy::I64, 64u32),
        (IrTy::I32, 32),
        (IrTy::Int(16), 16),
        (IrTy::I8, 8),
    ] {
        let top = (1i128 << (bits - 1)) - 1;
        let xs: Vec<i128> = [0, 1, 2, 3, 6, 7, 9, 10, 11, 99, 100, 101, 641, top, top - 1]
            .into_iter()
            .flat_map(|x| [x, -x, -x - 1])
            .filter(|x| *x >= -top - 1 && *x <= top)
            .collect();
        let divisors = [
            3i128,
            5,
            6,
            7,
            9,
            10,
            11,
            25,
            100,
            641,
            1000,
            top,
            top - 1,
            -3,
            -7,
            -10,
            -top,
        ];
        for c in divisors.into_iter().filter(|c| c.abs() <= top) {
            for op in [BinOp::Div, BinOp::Rem] {
                let o = same_answer(&division_main(ty, op, c, &xs));
                assert_eq!(
                    count(&o.funcs[0], |o| matches!(
                        o,
                        Op::Bin(BinOp::Div | BinOp::Rem, ..)
                    )),
                    0,
                    "{ty:?} {op:?} {c} still divides"
                );
                assert_eq!(
                    count(&o.funcs[0], |o| matches!(o, Op::Bin(BinOp::MulHi, ..))),
                    1,
                    "{ty:?} {op:?} {c}"
                );
            }
        }
        let mask = (1u128 << bits) - 1;
        let us: Vec<i128> = xs.iter().map(|x| (*x as u128 & mask) as i128).collect();
        let top_u = mask as i128;
        for c in [
            3i128,
            5,
            7,
            10,
            11,
            25,
            100,
            641,
            1000,
            top,
            top + 2,
            top_u,
            top_u - 1,
        ]
        .into_iter()
        .filter(|c| *c >= 3 && *c <= top_u)
        .filter(|c| !(*c as u128).is_power_of_two())
        {
            for op in [BinOp::UDiv, BinOp::URem] {
                let o = same_answer(&division_main(ty, op, c, &us));
                assert_eq!(
                    count(&o.funcs[0], |o| matches!(
                        o,
                        Op::Bin(BinOp::UDiv | BinOp::URem, ..)
                    )),
                    0,
                    "{ty:?} {op:?} {c} still divides"
                );
                assert_eq!(
                    count(&o.funcs[0], |o| matches!(o, Op::Bin(BinOp::UMulHi, ..))),
                    1,
                    "{ty:?} {op:?} {c}"
                );
            }
        }
    }
}

/// `same_answer` for modules whose divisor may be zero: only the shape is checked then.
fn same_answer_or_stop(m: &Module) -> Module {
    let mut o = m.clone();
    optimize(
        &mut o,
        Options {
            level: 1,
            ..Default::default()
        },
    );
    assert!(verify_module(&o).is_empty(), "{}", print_module(&o));
    o
}

#[test]
fn remainder_compared_with_zero_becomes_a_mask() {
    for (op, signed) in [(BinOp::Rem, true), (BinOp::URem, false)] {
        for cmp in [CmpOp::Eq, CmpOp::Ne] {
            for x in [0i128, 1, 2, 3, 7, 8, -1, -2, -3, -8, i64::MAX as i128] {
                let x = if signed { x } else { x & 0xffff_ffff_ffff_ffff };
                let mut d = Func::new("d", &[IrTy::I64], IrTy::Bool);
                let e = d.entry();
                let p = d.blocks[0].params[0];
                let c = d.emit(e, Op::Const(IrTy::I64, Const::Int(4)), Some(IrTy::I64));
                let r = d.emit(e, Op::Bin(op, p, c.unwrap()), Some(IrTy::I64));
                let z = d.emit(e, Op::Const(IrTy::I64, Const::Int(0)), Some(IrTy::I64));
                let t = d.emit(e, Op::Cmp(cmp, r.unwrap(), z.unwrap()), Some(IrTy::Bool));
                d.terminate(e, Term::Return(t));
                let mut m = Module::default();
                let id = m.add(d);
                let mut f = Func::new("main", &[], IrTy::Bool);
                let e = f.entry();
                let xv = f.emit(e, Op::Const(IrTy::I64, Const::Int(x)), Some(IrTy::I64));
                let t = f.emit(e, Op::Call(id, vec![xv.unwrap()]), Some(IrTy::Bool));
                f.terminate(e, Term::Return(t));
                m.add(f);
                let o = same_answer(&m);
                let d = &o.funcs[0];
                assert_eq!(
                    count(d, |o| matches!(
                        o,
                        Op::Bin(BinOp::Rem | BinOp::URem | BinOp::Sub, ..)
                    )),
                    0
                );
                assert_eq!(count(d, |o| matches!(o, Op::Bin(BinOp::And, ..))), 1);
            }
        }
    }
}

/// `main` computes `(x & 255) op y` on checked arithmetic, where `x` comes from a call so it is unknown.
fn range_main(op: BinOp, signed: bool, bound: i128, small: bool, x: i128) -> Module {
    let mut d = Func::new("d", &[], IrTy::I64);
    let e = d.entry();
    let c = d.emit(e, Op::Const(IrTy::I64, Const::Int(x)), Some(IrTy::I64));
    d.terminate(e, Term::Return(c));
    let mut m = Module::default();
    let id = m.add(d);
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let u = f.emit(e, Op::Call(id, vec![]), Some(IrTy::I64)).unwrap();
    let mask = f.emit(e, Op::Const(IrTy::I64, Const::Int(bound)), Some(IrTy::I64));
    let masked = f.emit(e, Op::Bin(BinOp::And, u, mask.unwrap()), Some(IrTy::I64));
    // `small` uses the masked value on both sides; otherwise the other side is the unknown value.
    let other = if small { masked.unwrap() } else { u };
    let r = f.emit(
        e,
        Op::Checked(op, signed, masked.unwrap(), other),
        Some(IrTy::I64),
    );
    f.terminate(e, Term::Return(r));
    m.add(f);
    m
}

#[test]
fn checks_that_cannot_fire_are_dropped() {
    for (op, signed) in [(BinOp::Add, true), (BinOp::Mul, true), (BinOp::Add, false)] {
        let o = same_answer(&range_main(op, signed, 255, true, 0x1234_5678));
        let main = o.funcs.iter().find(|f| f.name == "main").unwrap();
        assert_eq!(count(main, |o| matches!(o, Op::Checked(..))), 0, "{op:?}");
    }
    // The other operand is unknown: the check stays.
    let o = same_answer(&range_main(BinOp::Add, true, 255, false, 7));
    let main = o.funcs.iter().find(|f| f.name == "main").unwrap();
    assert_eq!(count(main, |o| matches!(o, Op::Checked(..))), 1);
    // A product that could overflow stays checked: (2^40) * (2^40).
    let o = same_answer(&range_main(BinOp::Mul, true, (1 << 40) - 1, true, 7));
    let main = o.funcs.iter().find(|f| f.name == "main").unwrap();
    assert_eq!(count(main, |o| matches!(o, Op::Checked(..))), 1);
}

/// `i = start; acc = 0; while i <cmp> limit { acc += i; i = i <op> step }; acc` with block parameters.
/// The limit is the constant `limit` or, when `None`, the function's parameter `n`.
fn counter_loop(
    start: Option<i128>,
    step: i128,
    op: BinOp,
    cmp: CmpOp,
    limit: Option<i128>,
) -> Func {
    let params: &[IrTy] = if limit.is_none() || start.is_none() {
        &[IrTy::I64]
    } else {
        &[]
    };
    let mut f = Func::new("main", params, IrTy::I64);
    let e = f.entry();
    let head = f.new_block(&[IrTy::I64, IrTy::I64]);
    let body = f.new_block(&[]);
    let done = f.new_block(&[]);
    let n = f.block_params(e).first().copied();
    let konst = |f: &mut Func, b, v: i128| {
        f.emit(b, Op::Const(IrTy::I64, Const::Int(v)), Some(IrTy::I64))
            .unwrap()
    };
    let first = match start {
        Some(s) => konst(&mut f, e, s),
        None => n.unwrap(),
    };
    let zero = konst(&mut f, e, 0);
    let to = |b, args| Target { block: b, args };
    f.terminate(e, Term::Jump(to(head, vec![first, zero])));
    let (i, acc) = (f.block_params(head)[0], f.block_params(head)[1]);
    let lim = match limit {
        Some(l) => konst(&mut f, head, l),
        None => n.unwrap(),
    };
    let c = f
        .emit(head, Op::Cmp(cmp, i, lim), Some(IrTy::Bool))
        .unwrap();
    f.terminate(head, Term::Branch(c, to(body, vec![]), to(done, vec![])));
    let acc2 = f
        .emit(body, Op::Checked(BinOp::Add, true, acc, i), Some(IrTy::I64))
        .unwrap();
    let k = konst(&mut f, body, step);
    let i2 = f
        .emit(body, Op::Checked(op, true, i, k), Some(IrTy::I64))
        .unwrap();
    f.terminate(body, Term::Jump(to(head, vec![i2, acc2])));
    f.terminate(done, Term::Return(Some(acc)));
    f
}

fn checks_left(mut f: Func) -> usize {
    ranges::run(&mut f);
    assert!(verify_func(&f).is_empty(), "{}", print_func(&f, None));
    count(&f, |o| matches!(o, Op::Checked(..)))
}

#[test]
fn a_counter_bounded_by_its_loop_test_cannot_overflow() {
    // The sum stays checked; the counter's own step goes when the test proves room for it.
    let up = |step, cmp| counter_loop(Some(0), step, BinOp::Add, cmp, None);
    assert_eq!(checks_left(up(1, CmpOp::Lt)), 1);
    // `i <= n` leaves `n = MAX`, so `i + 1` could pass it; a step of 2 could pass MAX with `i < n`.
    assert_eq!(checks_left(up(1, CmpOp::Le)), 2);
    assert_eq!(checks_left(up(2, CmpOp::Lt)), 2);
    // A constant bound leaves room for a bigger step, and counts the trips: the sum is at most
    // 4 * 9 or 11 * 10, so it needs no check either.
    let c = |step, cmp, limit| counter_loop(Some(0), step, BinOp::Add, cmp, Some(limit));
    assert_eq!(checks_left(c(3, CmpOp::Lt, 10)), 0);
    assert_eq!(checks_left(c(1, CmpOp::Le, 10)), 0);
    // Counting down while positive: the subtraction cannot go below zero.
    let down = counter_loop(None, 1, BinOp::Sub, CmpOp::Gt, Some(0));
    assert_eq!(checks_left(down), 1);
}

#[test]
fn a_sum_in_a_counted_loop_is_bounded_by_the_trip_count() {
    // `acc += i` for `i` in `0..1000`: the sum is at most 1000 * 999, so neither check is needed.
    let c = |limit| counter_loop(Some(0), 1, BinOp::Add, CmpOp::Lt, Some(limit));
    assert_eq!(checks_left(c(1000)), 0);
    // A trip count times a gain that passes `MAX` leaves the sum checked.
    assert_eq!(checks_left(c(1 << 62)), 1);
    // A step above one counts the trips too, and so does a counter going down.
    assert_eq!(
        checks_left(counter_loop(Some(0), 3, BinOp::Add, CmpOp::Lt, Some(1000))),
        0
    );
    assert_eq!(
        checks_left(counter_loop(Some(0), 2, BinOp::Add, CmpOp::Le, Some(1000))),
        0
    );
    assert_eq!(
        checks_left(counter_loop(Some(1000), 1, BinOp::Sub, CmpOp::Gt, Some(0))),
        0
    );
    // A count that is not known (the limit is a parameter) leaves the sum checked.
    assert_eq!(
        checks_left(counter_loop(Some(0), 3, BinOp::Add, CmpOp::Lt, None)),
        2
    );
}

/// `i = 0; n = 0; while i < 1000 { if i & 1 == 0 { n += 1 }; i += 1 }; n`, the `if` as two sides
/// that meet at a join block (`select` when the sides are `ifconv`ed). `through_select` builds the
/// `select` by hand instead.
fn conditional_counter(limit: i128, through_select: bool) -> Func {
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let head = f.new_block(&[IrTy::I64, IrTy::I64]);
    let body = f.new_block(&[]);
    let done = f.new_block(&[]);
    let konst = |f: &mut Func, b, v: i128| {
        f.emit(b, Op::Const(IrTy::I64, Const::Int(v)), Some(IrTy::I64))
            .unwrap()
    };
    let to = |b, args| Target { block: b, args };
    let (zero, lim) = (konst(&mut f, e, 0), konst(&mut f, e, limit));
    f.terminate(e, Term::Jump(to(head, vec![zero, zero])));
    let (i, n) = (f.block_params(head)[0], f.block_params(head)[1]);
    let c = f
        .emit(head, Op::Cmp(CmpOp::Lt, i, lim), Some(IrTy::Bool))
        .unwrap();
    f.terminate(head, Term::Branch(c, to(body, vec![]), to(done, vec![])));
    let one = konst(&mut f, body, 1);
    let low = f
        .emit(body, Op::Bin(BinOp::And, i, one), Some(IrTy::I64))
        .unwrap();
    let even = f
        .emit(body, Op::Cmp(CmpOp::Eq, low, zero), Some(IrTy::Bool))
        .unwrap();
    let n1 = f
        .emit(body, Op::Checked(BinOp::Add, true, n, one), Some(IrTy::I64))
        .unwrap();
    let i2 = f
        .emit(body, Op::Checked(BinOp::Add, true, i, one), Some(IrTy::I64))
        .unwrap();
    if through_select {
        let pick = f
            .emit(body, Op::Select(even, n1, n), Some(IrTy::I64))
            .unwrap();
        f.terminate(body, Term::Jump(to(head, vec![i2, pick])));
    } else {
        let (yes, no) = (f.new_block(&[]), f.new_block(&[]));
        let join = f.new_block(&[IrTy::I64]);
        f.terminate(body, Term::Branch(even, to(yes, vec![]), to(no, vec![])));
        f.terminate(yes, Term::Jump(to(join, vec![n1])));
        f.terminate(no, Term::Jump(to(join, vec![n])));
        let x = f.block_params(join)[0];
        f.terminate(join, Term::Jump(to(head, vec![i2, x])));
    }
    f.terminate(done, Term::Return(Some(n)));
    f
}

#[test]
fn a_counter_bumped_on_one_side_of_an_if_is_bounded_by_the_trip_count() {
    // Both checks (the counter and `n += 1`) go for 1000 passes, with the bump in a `select`
    // or behind a join block. (The answers and the traps are checked at the source level.)
    for sel in [false, true] {
        assert_eq!(
            checks_left(conditional_counter(1000, sel)),
            0,
            "select {sel}"
        );
    }
}

#[test]
fn a_counter_nothing_bounds_stays_checked() {
    // The test looks at another value, or the counter may start negative.
    let other = counter_loop(Some(0), 1, BinOp::Add, CmpOp::Lt, None);
    let mut other = other;
    // Compare the accumulator (the second block parameter) instead of the counter.
    let head = BlockId(1);
    let acc = other.block_params(head)[1];
    let c = other.blocks[1]
        .insts
        .iter()
        .copied()
        .find(|i| matches!(other.insts[*i].op, Op::Cmp(..)))
        .unwrap();
    if let Op::Cmp(_, a, _) = &mut other.insts[c].op {
        *a = acc;
    }
    assert_eq!(checks_left(other), 2);
    assert_eq!(
        checks_left(counter_loop(Some(-5), 1, BinOp::Add, CmpOp::Lt, None)),
        2
    );
}

#[test]
fn loops_with_dropped_checks_give_the_same_answers() {
    let cases = [
        (Some(0), 1, BinOp::Add, CmpOp::Lt, 10),
        (Some(0), 3, BinOp::Add, CmpOp::Lt, 10),
        (Some(0), 1, BinOp::Add, CmpOp::Le, 10),
        (Some(-5), 1, BinOp::Add, CmpOp::Lt, 3),
        // The step passes MAX: both engines stop.
        (
            Some(i64::MAX as i128 - 3),
            2,
            BinOp::Add,
            CmpOp::Lt,
            i64::MAX as i128,
        ),
        // The test is on the unsigned reading.
        (Some(0), 2, BinOp::Add, CmpOp::ULt, 9),
    ];
    for (start, step, op, cmp, limit) in cases {
        let m = module_of(counter_loop(start, step, op, cmp, Some(limit)));
        both(&m);
    }
}

/// `fn main(a, b) { acc = 0; i = 0; while i < n { acc += <body op> a b; i += 1 }; acc }` where the
/// loop is entered through a branch (`a < b`) when `guarded`, so it has no preheader of its own.
fn invariant_loop(body: BinOp, guarded: bool, n: i128) -> Func {
    let mut f = Func::new("main", &[IrTy::I64, IrTy::I64], IrTy::I64);
    let e = f.entry();
    let (a, b) = (f.block_params(e)[0], f.block_params(e)[1]);
    let head = f.new_block(&[IrTy::I64, IrTy::I64]);
    let step = f.new_block(&[]);
    let done = f.new_block(&[IrTy::I64]);
    let konst = |f: &mut Func, blk, v: i128| {
        f.emit(blk, Op::Const(IrTy::I64, Const::Int(v)), Some(IrTy::I64))
            .unwrap()
    };
    let to = |blk, args| Target { block: blk, args };
    let zero = konst(&mut f, e, 0);
    if guarded {
        let c = f
            .emit(e, Op::Cmp(CmpOp::Lt, a, b), Some(IrTy::Bool))
            .unwrap();
        f.terminate(
            e,
            Term::Branch(c, to(head, vec![zero, zero]), to(done, vec![zero])),
        );
    } else {
        f.terminate(e, Term::Jump(to(head, vec![zero, zero])));
    }
    let (i, acc) = (f.block_params(head)[0], f.block_params(head)[1]);
    let lim = konst(&mut f, head, n);
    let c = f
        .emit(head, Op::Cmp(CmpOp::Lt, i, lim), Some(IrTy::Bool))
        .unwrap();
    f.terminate(head, Term::Branch(c, to(step, vec![]), to(done, vec![acc])));
    let k = f.emit(step, Op::Bin(body, a, b), Some(IrTy::I64)).unwrap();
    let acc2 = f
        .emit(step, Op::Bin(BinOp::Add, acc, k), Some(IrTy::I64))
        .unwrap();
    let one = konst(&mut f, step, 1);
    let i2 = f
        .emit(step, Op::Bin(BinOp::Add, i, one), Some(IrTy::I64))
        .unwrap();
    f.terminate(step, Term::Jump(to(head, vec![i2, acc2])));
    let r = f.block_params(done)[0];
    f.terminate(done, Term::Return(Some(r)));
    f
}

fn in_loop_blocks(f: &Func, p: impl Fn(&Op) -> bool) -> bool {
    // Blocks 1 and 2 are the loop's header and step.
    [1usize, 2]
        .iter()
        .any(|b| f.blocks[*b].insts.iter().any(|i| p(&f.insts[*i].op)))
}

fn same_results(f: &Func, args: &[(i128, i128)]) {
    let mut g = f.clone();
    assert!(licm::run(&mut g), "{}", print_func(f, None));
    assert!(verify_func(&g).is_empty(), "{}", print_func(&g, None));
    let (m, n) = (module_of(f.clone()), module_of(g));
    for &(x, y) in args {
        let a = [Val::Int(x as u128), Val::Int(y as u128)];
        assert_eq!(
            run_full(&m, "main", &a).result,
            run_full(&n, "main", &a).result
        );
    }
}

#[test]
fn invariant_arithmetic_moves_in_front_of_the_loop() {
    for guarded in [false, true] {
        let f = invariant_loop(BinOp::Mul, guarded, 5);
        assert!(in_loop_blocks(&f, |o| matches!(o, Op::Bin(BinOp::Mul, ..))));
        let mut g = f.clone();
        assert!(licm::run(&mut g));
        assert!(!in_loop_blocks(&g, |o| matches!(
            o,
            Op::Bin(BinOp::Mul, ..)
        )));
        // A guarded loop gets a block of its own for the product; an unguarded one reuses the entry.
        assert_eq!(g.blocks.len(), f.blocks.len() + usize::from(guarded));
        same_results(&f, &[(3, 4), (4, 3), (0, 0), (7, 7), (1 << 40, 5)]);
    }
}

#[test]
fn division_stays_in_the_loop_because_it_can_stop() {
    // `a / b` with b = 0 stops, and the loop may run zero times.
    let mut g = invariant_loop(BinOp::UDiv, false, 0);
    assert!(!licm::run(&mut g));
    assert!(in_loop_blocks(&g, |o| matches!(
        o,
        Op::Bin(BinOp::UDiv, ..)
    )));
}

#[test]
fn a_load_moves_only_when_the_loop_writes_no_memory() {
    // `s = slot; store s, a; while i < 3 { acc += load s; [store s, i] }`
    let build = |writes: bool| {
        let mut f = Func::new("main", &[IrTy::I64], IrTy::I64);
        let e = f.entry();
        let a = f.block_params(e)[0];
        let head = f.new_block(&[IrTy::I64, IrTy::I64]);
        let step = f.new_block(&[]);
        let done = f.new_block(&[IrTy::I64]);
        let to = |blk, args| Target { block: blk, args };
        let s = f.emit(e, Op::Slot(8, 8), Some(IrTy::Ptr)).unwrap();
        f.emit(e, Op::Store(s, a), None);
        let zero = f
            .emit(e, Op::Const(IrTy::I64, Const::Int(0)), Some(IrTy::I64))
            .unwrap();
        f.terminate(e, Term::Jump(to(head, vec![zero, zero])));
        let (i, acc) = (f.block_params(head)[0], f.block_params(head)[1]);
        let three = f
            .emit(head, Op::Const(IrTy::I64, Const::Int(3)), Some(IrTy::I64))
            .unwrap();
        let c = f
            .emit(head, Op::Cmp(CmpOp::Lt, i, three), Some(IrTy::Bool))
            .unwrap();
        f.terminate(head, Term::Branch(c, to(step, vec![]), to(done, vec![acc])));
        let v = f
            .emit(step, Op::Load(IrTy::I64, s), Some(IrTy::I64))
            .unwrap();
        let acc2 = f
            .emit(step, Op::Bin(BinOp::Add, acc, v), Some(IrTy::I64))
            .unwrap();
        if writes {
            f.emit(step, Op::Store(s, i), None);
        }
        let one = f
            .emit(step, Op::Const(IrTy::I64, Const::Int(1)), Some(IrTy::I64))
            .unwrap();
        let i2 = f
            .emit(step, Op::Bin(BinOp::Add, i, one), Some(IrTy::I64))
            .unwrap();
        f.terminate(step, Term::Jump(to(head, vec![i2, acc2])));
        let r = f.block_params(done)[0];
        f.terminate(done, Term::Return(Some(r)));
        f
    };
    let f = build(false);
    same_results(&f, &[(5, 0), (9, 0)]);
    let mut g = f.clone();
    licm::run(&mut g);
    assert!(!in_loop_blocks(&g, |o| matches!(o, Op::Load(..))));
    let mut w = build(true);
    assert!(!licm::run(&mut w));
    assert!(in_loop_blocks(&w, |o| matches!(o, Op::Load(..))));
}

#[test]
fn a_comparison_that_only_decides_its_branch_stays_in_the_loop() {
    // The loop's own test is `i < n` against a constant: compared in place, it needs no register.
    let f = invariant_loop(BinOp::Mul, false, 5);
    let mut g = f.clone();
    licm::run(&mut g);
    assert!(in_loop_blocks(&g, |o| matches!(o, Op::Cmp(..))));
    assert!(!in_loop_blocks(&g, |o| matches!(
        o,
        Op::Bin(BinOp::Mul, ..)
    )));
}

#[test]
fn a_loop_is_laid_out_with_its_test_at_the_bottom() {
    // entry, head, body, done  ->  entry, body, head, done
    let f = counter_loop(Some(0), 1, BinOp::Add, CmpOp::Lt, Some(10));
    let mut g = f.clone();
    assert!(layout::run(&mut g));
    assert!(verify_func(&g).is_empty(), "{}", print_func(&g, None));
    let is_head = |b: &Block| matches!(b.term, Some(Term::Branch(..)));
    let at = g.blocks.iter().position(is_head).unwrap();
    assert_eq!(at, g.blocks.len() - 2, "{}", print_func(&g, None));
    // The body jumps to the block right after it, the header branches back up.
    let Some(Term::Jump(t)) = &g.blocks[at - 1].term else {
        panic!("{}", print_func(&g, None))
    };
    assert_eq!(t.block.0 as usize, at);
    assert!(!layout::run(&mut g), "a second run changes nothing");
    let (a, b) = (module_of(f), module_of(g));
    assert_eq!(
        run_full(&a, "main", &[]).result,
        run_full(&b, "main", &[]).result
    );
}

#[test]
fn blocks_that_stop_go_last() {
    let mut f = Func::new("main", &[IrTy::I64], IrTy::I64);
    let e = f.entry();
    let a = f.block_params(e)[0];
    let bad = f.new_block(&[]);
    let ok = f.new_block(&[]);
    let c = f
        .emit(e, Op::Cmp(CmpOp::Ne, a, a), Some(IrTy::Bool))
        .unwrap();
    let to = |block| Target {
        block,
        args: vec![],
    };
    f.terminate(e, Term::Branch(c, to(bad), to(ok)));
    f.terminate(bad, Term::Stop("no".into(), Span::default()));
    f.terminate(ok, Term::Return(Some(a)));
    assert!(layout::run(&mut f));
    assert!(matches!(f.blocks[2].term, Some(Term::Stop(..))));
    assert!(verify_func(&f).is_empty(), "{}", print_func(&f, None));
    let m = module_of(f);
    assert_eq!(run_full(&m, "main", &[Val::Int(7)]).result, Ok(Val::Int(7)));
}

/// `fn sum(n, acc) { if n == 0 { acc } else { sum(n - 1, acc + n) } }` and `main` calling it. With
/// `leak`, the call also gets the address of a slot as a third argument.
fn tail_sum(n: i128, leak: bool) -> Module {
    let mut m = Module::default();
    let mut tys = vec![IrTy::I64, IrTy::I64];
    if leak {
        tys.push(IrTy::Ptr);
    }
    let mut s = Func::new("sum", &tys, IrTy::I64);
    let e = s.entry();
    let (nv, acc) = (s.block_params(e)[0], s.block_params(e)[1]);
    let done = s.new_block(&[]);
    let rec = s.new_block(&[]);
    let to = |block| Target {
        block,
        args: vec![],
    };
    let zero = s
        .emit(e, Op::Const(IrTy::I64, Const::Int(0)), Some(IrTy::I64))
        .unwrap();
    let c = s
        .emit(e, Op::Cmp(CmpOp::Eq, nv, zero), Some(IrTy::Bool))
        .unwrap();
    s.terminate(e, Term::Branch(c, to(done), to(rec)));
    s.terminate(done, Term::Return(Some(acc)));
    let one = s
        .emit(rec, Op::Const(IrTy::I64, Const::Int(1)), Some(IrTy::I64))
        .unwrap();
    let n1 = s
        .emit(rec, Op::Bin(BinOp::Sub, nv, one), Some(IrTy::I64))
        .unwrap();
    let a1 = s
        .emit(rec, Op::Bin(BinOp::Add, acc, nv), Some(IrTy::I64))
        .unwrap();
    let mut args = vec![n1, a1];
    if leak {
        let slot = s.emit(rec, Op::Slot(8, 8), Some(IrTy::Ptr)).unwrap();
        args.push(slot);
    }
    let r = s
        .emit(rec, Op::Call(FuncId(0), args), Some(IrTy::I64))
        .unwrap();
    s.terminate(rec, Term::Return(Some(r)));
    m.add(s);
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let k = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(n)), Some(IrTy::I64))
        .unwrap();
    let z = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(0)), Some(IrTy::I64))
        .unwrap();
    let mut args = vec![k, z];
    if leak {
        let slot = f.emit(e, Op::Slot(8, 8), Some(IrTy::Ptr)).unwrap();
        args.push(slot);
    }
    let r = f
        .emit(e, Op::Call(FuncId(0), args), Some(IrTy::I64))
        .unwrap();
    f.terminate(e, Term::Return(Some(r)));
    m.add(f);
    m
}

#[test]
fn a_tail_call_to_itself_becomes_a_loop() {
    let (o, before, after) = both(&tail_sum(1000, false));
    assert_eq!(before, after);
    assert_eq!(before, Val::Int(500500));
    let sum = o.funcs.iter().find(|f| f.name == "sum").unwrap();
    assert_eq!(
        count(sum, |o| matches!(o, Op::Call(..))),
        0,
        "{}",
        print_func(sum, None)
    );
}

#[test]
fn a_tail_call_that_gets_a_slot_address_stays_a_call() {
    let m = tail_sum(10, true);
    let mut o = m.clone();
    optimize(&mut o, Options::default());
    let sum = o.funcs.iter().find(|f| f.name == "sum").unwrap();
    assert_eq!(count(sum, |o| matches!(o, Op::Call(..))), 1);
}

#[test]
fn a_value_copied_between_two_slots_is_split_into_pieces() {
    // a = {x, y}; b = a (whole copy); x + y read back from b
    let mut f = Func::new("main", &[IrTy::I64, IrTy::I64], IrTy::I64);
    let e = f.entry();
    let (x, y) = (f.block_params(e)[0], f.block_params(e)[1]);
    let a = f.emit(e, Op::Slot(16, 8), Some(IrTy::Ptr)).unwrap();
    let b = f.emit(e, Op::Slot(16, 8), Some(IrTy::Ptr)).unwrap();
    let eight = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(8)), Some(IrTy::I64))
        .unwrap();
    let sixteen = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(16)), Some(IrTy::I64))
        .unwrap();
    let a8 = f.emit(e, Op::PtrAdd(a, eight), Some(IrTy::Ptr)).unwrap();
    f.emit(e, Op::Store(a, x), None);
    f.emit(e, Op::Store(a8, y), None);
    f.emit(e, Op::MemCopy(b, a, sixteen), None);
    let b8 = f.emit(e, Op::PtrAdd(b, eight), Some(IrTy::Ptr)).unwrap();
    let bx = f.emit(e, Op::Load(IrTy::I64, b), Some(IrTy::I64)).unwrap();
    let by = f.emit(e, Op::Load(IrTy::I64, b8), Some(IrTy::I64)).unwrap();
    let s = f
        .emit(e, Op::Bin(BinOp::Sub, bx, by), Some(IrTy::I64))
        .unwrap();
    f.terminate(e, Term::Return(Some(s)));
    let mut g = f.clone();
    assert!(split::run(&mut g));
    assert_eq!(count(&g, |o| matches!(o, Op::MemCopy(..))), 0);
    optimize_func(&mut g);
    assert_eq!(
        count(&g, |o| matches!(o, Op::Slot(..))),
        0,
        "{}",
        print_func(&g, None)
    );
    let (m, n) = (module_of(f), module_of(g));
    for (p, q) in [(5u128, 3u128), (0, 9)] {
        let a = [Val::Int(p), Val::Int(q)];
        assert_eq!(
            run_full(&m, "main", &a).result,
            run_full(&n, "main", &a).result
        );
    }
}

#[test]
fn a_counter_that_wraps_with_a_mask_keeps_a_small_range() {
    // x = 1; while i < 10 { x = (x + 3) & 65535 }: widening alone would send x to MAX.
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let head = f.new_block(&[IrTy::I64, IrTy::I64]);
    let body = f.new_block(&[]);
    let done = f.new_block(&[]);
    let konst = |f: &mut Func, b, v: i128| {
        f.emit(b, Op::Const(IrTy::I64, Const::Int(v)), Some(IrTy::I64))
            .unwrap()
    };
    let to = |block, args| Target { block, args };
    let (zero, one) = (konst(&mut f, e, 0), konst(&mut f, e, 1));
    f.terminate(e, Term::Jump(to(head, vec![zero, one])));
    let (i, x) = (f.block_params(head)[0], f.block_params(head)[1]);
    let ten = konst(&mut f, head, 10);
    let c = f
        .emit(head, Op::Cmp(CmpOp::Lt, i, ten), Some(IrTy::Bool))
        .unwrap();
    f.terminate(head, Term::Branch(c, to(body, vec![]), to(done, vec![])));
    let three = konst(&mut f, body, 3);
    let x2 = f
        .emit(
            body,
            Op::Checked(BinOp::Add, true, x, three),
            Some(IrTy::I64),
        )
        .unwrap();
    let mask = konst(&mut f, body, 65535);
    let x3 = f
        .emit(body, Op::Bin(BinOp::And, x2, mask), Some(IrTy::I64))
        .unwrap();
    let k = konst(&mut f, body, 1);
    let i2 = f
        .emit(body, Op::Bin(BinOp::Add, i, k), Some(IrTy::I64))
        .unwrap();
    f.terminate(body, Term::Jump(to(head, vec![i2, x3])));
    f.terminate(done, Term::Return(Some(x)));
    assert_eq!(checks_left(f), 0);
}

/// `main(x)`: `a = mulhi x, c` in the entry and again, with its own copy of the constant, in the
/// block after it; the sum of both is returned.
fn twice_mulhi() -> Func {
    let mut f = Func::new("main", &[IrTy::I64], IrTy::I64);
    let e = f.entry();
    let next = f.new_block(&[]);
    let x = f.block_params(e)[0];
    let c1 = f
        .emit(
            e,
            Op::Const(IrTy::I64, Const::Int(0x6666_6666_6666_6667)),
            Some(IrTy::I64),
        )
        .unwrap();
    let a = f
        .emit(e, Op::Bin(BinOp::MulHi, x, c1), Some(IrTy::I64))
        .unwrap();
    f.terminate(
        e,
        Term::Jump(Target {
            block: next,
            args: vec![],
        }),
    );
    let c2 = f
        .emit(
            next,
            Op::Const(IrTy::I64, Const::Int(0x6666_6666_6666_6667)),
            Some(IrTy::I64),
        )
        .unwrap();
    let b = f
        .emit(next, Op::Bin(BinOp::MulHi, x, c2), Some(IrTy::I64))
        .unwrap();
    let s = f
        .emit(next, Op::Bin(BinOp::Add, a, b), Some(IrTy::I64))
        .unwrap();
    f.terminate(next, Term::Return(Some(s)));
    f
}

#[test]
fn an_operation_repeated_under_a_dominating_copy_is_shared() {
    let f = twice_mulhi();
    let mut g = f.clone();
    assert!(cse::run(&mut g));
    assert!(verify_func(&g).is_empty(), "{}", print_func(&g, None));
    assert_eq!(count(&g, |o| matches!(o, Op::Bin(BinOp::MulHi, ..))), 1);
    for x in [
        -1000i128,
        -1,
        0,
        1,
        7,
        12345,
        i64::MAX as i128,
        i64::MIN as i128,
    ] {
        let (m0, m1) = (module_of(f.clone()), module_of(g.clone()));
        assert_eq!(
            run_full(&m0, "main", &[Val::Int(x as u64 as u128)]).result,
            run_full(&m1, "main", &[Val::Int(x as u64 as u128)]).result
        );
    }
}

#[test]
fn operations_in_sibling_branches_are_not_shared() {
    // Neither arm dominates the other, so both keep their own `x - y`.
    let mut f = Func::new("main", &[IrTy::I64, IrTy::I64], IrTy::I64);
    let e = f.entry();
    let (l, r) = (f.new_block(&[]), f.new_block(&[]));
    let join = f.new_block(&[IrTy::I64]);
    let (x, y) = (f.block_params(e)[0], f.block_params(e)[1]);
    let zero = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(0)), Some(IrTy::I64))
        .unwrap();
    let c = f
        .emit(e, Op::Cmp(CmpOp::Lt, x, zero), Some(IrTy::Bool))
        .unwrap();
    f.terminate(
        e,
        Term::Branch(
            c,
            Target {
                block: l,
                args: vec![],
            },
            Target {
                block: r,
                args: vec![],
            },
        ),
    );
    for b in [l, r] {
        let d = f
            .emit(b, Op::Bin(BinOp::Sub, x, y), Some(IrTy::I64))
            .unwrap();
        f.terminate(
            b,
            Term::Jump(Target {
                block: join,
                args: vec![d],
            }),
        );
    }
    let p = f.block_params(join)[0];
    f.terminate(join, Term::Return(Some(p)));
    let mut g = f.clone();
    assert!(!cse::run(&mut g));
    assert_eq!(count(&g, |o| matches!(o, Op::Bin(BinOp::Sub, ..))), 2);
}

#[test]
fn a_signed_division_of_a_known_non_negative_number_becomes_unsigned() {
    // `(x & 255) / 10` and `% 10` are unsigned; `x / 10` keeps its sign handling.
    let mut f = Func::new("main", &[IrTy::I64], IrTy::I64);
    let e = f.entry();
    let x = f.block_params(e)[0];
    let k = |f: &mut Func, n| {
        f.emit(e, Op::Const(IrTy::I64, Const::Int(n)), Some(IrTy::I64))
            .unwrap()
    };
    let (m, t) = (k(&mut f, 255), k(&mut f, 10));
    let small = f
        .emit(e, Op::Bin(BinOp::And, x, m), Some(IrTy::I64))
        .unwrap();
    let q = f
        .emit(e, Op::Bin(BinOp::Div, small, t), Some(IrTy::I64))
        .unwrap();
    let r = f
        .emit(e, Op::Bin(BinOp::Rem, small, t), Some(IrTy::I64))
        .unwrap();
    let w = f
        .emit(e, Op::Bin(BinOp::Div, x, t), Some(IrTy::I64))
        .unwrap();
    let a = f
        .emit(e, Op::Bin(BinOp::Add, q, r), Some(IrTy::I64))
        .unwrap();
    let s = f
        .emit(e, Op::Bin(BinOp::Add, a, w), Some(IrTy::I64))
        .unwrap();
    f.terminate(e, Term::Return(Some(s)));
    let mut g = f.clone();
    assert!(ranges::run(&mut g));
    assert_eq!(
        count(&g, |o| matches!(o, Op::Bin(BinOp::UDiv | BinOp::URem, ..))),
        2
    );
    assert_eq!(count(&g, |o| matches!(o, Op::Bin(BinOp::Div, ..))), 1);
    let mut full = module_of(f.clone());
    optimize(&mut full, Options::default());
    for x in [
        -1000i128,
        -11,
        -1,
        0,
        1,
        9,
        10,
        255,
        256,
        99999,
        i64::MAX as i128,
        i64::MIN as i128,
    ] {
        assert_eq!(
            run_full(&module_of(f.clone()), "main", &[Val::Int(x as u64 as u128)]).result,
            run_full(&full, "main", &[Val::Int(x as u64 as u128)]).result,
            "x = {x}"
        );
    }
}

/// `fn fib(n) { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }` with the sum written as
/// `first + second` or `second + first`, and `main` returning `fib(k)`.
fn fib_module(k: i128, swap: bool) -> Module {
    let mut m = Module::default();
    let mut s = Func::new("fib", &[IrTy::I64], IrTy::I64);
    let e = s.entry();
    let n = s.block_params(e)[0];
    let base = s.new_block(&[]);
    let rec = s.new_block(&[]);
    let to = |block| Target {
        block,
        args: vec![],
    };
    let two = s
        .emit(e, Op::Const(IrTy::I64, Const::Int(2)), Some(IrTy::I64))
        .unwrap();
    let c = s
        .emit(e, Op::Cmp(CmpOp::Lt, n, two), Some(IrTy::Bool))
        .unwrap();
    s.terminate(e, Term::Branch(c, to(base), to(rec)));
    s.terminate(base, Term::Return(Some(n)));
    let one = s
        .emit(rec, Op::Const(IrTy::I64, Const::Int(1)), Some(IrTy::I64))
        .unwrap();
    let n1 = s
        .emit(rec, Op::Bin(BinOp::Sub, n, one), Some(IrTy::I64))
        .unwrap();
    let a = s
        .emit(rec, Op::Call(FuncId(0), vec![n1]), Some(IrTy::I64))
        .unwrap();
    let n2 = s
        .emit(rec, Op::Bin(BinOp::Sub, n, two), Some(IrTy::I64))
        .unwrap();
    let b = s
        .emit(rec, Op::Call(FuncId(0), vec![n2]), Some(IrTy::I64))
        .unwrap();
    let (x, y) = if swap { (b, a) } else { (a, b) };
    let r = s
        .emit(rec, Op::Checked(BinOp::Add, true, x, y), Some(IrTy::I64))
        .unwrap();
    s.terminate(rec, Term::Return(Some(r)));
    m.add(s);
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let kv = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(k)), Some(IrTy::I64))
        .unwrap();
    let r = f
        .emit(e, Op::Call(FuncId(0), vec![kv]), Some(IrTy::I64))
        .unwrap();
    f.terminate(e, Term::Return(Some(r)));
    m.add(f);
    m
}

#[test]
fn the_last_call_of_a_sum_becomes_a_loop() {
    for swap in [false, true] {
        for (k, want) in [(0, 0), (1, 1), (2, 1), (10, 55), (20, 6765)] {
            let (o, before, after) = both(&fib_module(k, swap));
            assert_eq!((before, after), (Val::Int(want), Val::Int(want)));
            let fib = o.funcs.iter().find(|f| f.name == "fib").unwrap();
            // The loop's call was replaced by a copy of the function, which brings its own loop
            // call and the slow paths of the guards; without the copy there would be two calls.
            assert_eq!(
                count(fib, |o| matches!(o, Op::Call(g, _) if *g == FuncId(0))),
                3,
                "{}",
                print_func(fib, None)
            );
        }
    }
}

/// `fn s(n, a, b, c) { if n == 0 { 0 } else { a + s(n - 1, b, c, a) } }` in `i8`, so the terms are
/// `a + (b + (c + 0))` and `main` returns `s(3, x, y, z)`.
fn rotating_sum(args: [i128; 3]) -> Module {
    let t = IrTy::I8;
    let mut m = Module::default();
    let mut s = Func::new("s", &[t, t, t, t], t);
    let e = s.entry();
    let p = s.block_params(e).to_vec();
    let done = s.new_block(&[]);
    let rec = s.new_block(&[]);
    let to = |block| Target {
        block,
        args: vec![],
    };
    let zero = s.emit(e, Op::Const(t, Const::Int(0)), Some(t)).unwrap();
    let c = s
        .emit(e, Op::Cmp(CmpOp::Eq, p[0], zero), Some(IrTy::Bool))
        .unwrap();
    s.terminate(e, Term::Branch(c, to(done), to(rec)));
    let z = s.emit(done, Op::Const(t, Const::Int(0)), Some(t)).unwrap();
    s.terminate(done, Term::Return(Some(z)));
    let one = s.emit(rec, Op::Const(t, Const::Int(1)), Some(t)).unwrap();
    let n1 = s
        .emit(rec, Op::Bin(BinOp::Sub, p[0], one), Some(t))
        .unwrap();
    let r = s
        .emit(
            rec,
            Op::Call(FuncId(0), vec![n1, p[2], p[3], p[1]]),
            Some(t),
        )
        .unwrap();
    let sum = s
        .emit(rec, Op::Checked(BinOp::Add, true, p[1], r), Some(t))
        .unwrap();
    s.terminate(rec, Term::Return(Some(sum)));
    m.add(s);
    let mut f = Func::new("main", &[], t);
    let e = f.entry();
    let mut call = vec![f.emit(e, Op::Const(t, Const::Int(3)), Some(t)).unwrap()];
    for a in args {
        call.push(f.emit(e, Op::Const(t, Const::Int(a)), Some(t)).unwrap());
    }
    let r = f.emit(e, Op::Call(FuncId(0), call), Some(t)).unwrap();
    f.terminate(e, Term::Return(Some(r)));
    m.add(f);
    m
}

#[test]
fn a_regrouped_signed_sum_stops_where_the_original_stops() {
    // Mixed signs, overflow only in the original order, overflow in both, and none at all.
    let cases: [([i128; 3], bool); 8] = [
        ([-100, 100, 100], true),
        ([100, 100, -100], false),
        ([100, -100, 100], false),
        ([60, 60, 60], true),
        ([30, 40, 50], false),
        ([-60, -60, -60], true),
        ([-128, 127, -1], false),
        ([127, 1, -1], false),
    ];
    for (args, stops) in cases {
        let m = rotating_sum(args);
        let before = run_full(&m, "main", &[]);
        assert_eq!(before.result.is_err(), stops, "{args:?}");
        let mut o = m.clone();
        optimize(&mut o, Options::default());
        assert!(verify_module(&o).is_empty(), "{}", print_module(&o));
        let after = run_full(&o, "main", &[]);
        assert_eq!(before.result, after.result, "{args:?}");
    }
}

#[test]
fn a_signed_sum_of_non_negative_terms_is_a_loop_with_a_way_out() {
    let m = rotating_sum([30, 40, 50]);
    let mut o = m.clone();
    optimize(&mut o, Options::default());
    let s = o.funcs.iter().find(|f| f.name == "s").unwrap();
    // The loop has no call left; the one that remains is the slow path of the guard.
    assert_eq!(
        count(s, |o| matches!(o, Op::Call(g, _) if *g == FuncId(0))),
        1
    );
}

#[test]
fn every_mix_of_signs_stops_or_not_as_before() {
    let vals = [-128, -64, -1, 30, 100, 127];
    for a in vals {
        for b in vals {
            for c in vals {
                let m = rotating_sum([a, b, c]);
                let before = run_full(&m, "main", &[]);
                let mut o = m.clone();
                optimize(&mut o, Options::default());
                let after = run_full(&o, "main", &[]);
                assert_eq!(before.result, after.result, "{:?}", [a, b, c]);
            }
        }
    }
}

/// `main(n)`: `i = 0; if i < n { if i >=u n { return 1 } else { return 2 } } else { return 3 }`.
fn bounds_guard() -> Func {
    let mut f = Func::new("main", &[IrTy::I64], IrTy::I64);
    let e = f.entry();
    let (inside, out, bad, good) = (
        f.new_block(&[]),
        f.new_block(&[]),
        f.new_block(&[]),
        f.new_block(&[]),
    );
    let n = f.block_params(e)[0];
    let i = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(0)), Some(IrTy::I64))
        .unwrap();
    let c = f
        .emit(e, Op::Cmp(CmpOp::Lt, i, n), Some(IrTy::Bool))
        .unwrap();
    f.terminate(
        e,
        Term::Branch(
            c,
            Target {
                block: inside,
                args: vec![],
            },
            Target {
                block: out,
                args: vec![],
            },
        ),
    );
    let d = f
        .emit(inside, Op::Cmp(CmpOp::UGe, i, n), Some(IrTy::Bool))
        .unwrap();
    f.terminate(
        inside,
        Term::Branch(
            d,
            Target {
                block: bad,
                args: vec![],
            },
            Target {
                block: good,
                args: vec![],
            },
        ),
    );
    for (b, k) in [(bad, 1), (good, 2), (out, 3)] {
        let v = f
            .emit(b, Op::Const(IrTy::I64, Const::Int(k)), Some(IrTy::I64))
            .unwrap();
        f.terminate(b, Term::Return(Some(v)));
    }
    f
}

#[test]
fn an_unsigned_bounds_check_after_the_signed_guard_is_decided() {
    let f = bounds_guard();
    let mut g = f.clone();
    assert!(ranges::run(&mut g));
    assert_eq!(count(&g, |o| matches!(o, Op::Cmp(CmpOp::UGe, ..))), 0);
    for n in [-5i128, 0, 1, 7] {
        let (a, b) = (module_of(f.clone()), module_of(g.clone()));
        let arg = [Val::Int(n as u64 as u128)];
        assert_eq!(
            run_full(&a, "main", &arg).result,
            run_full(&b, "main", &arg).result
        );
    }
}

/// `main()`: a 24-byte slot `s`; `bump(s)` adds 1 to its second word and the program stores 5 in it,
/// calls `bump`, and returns the word. `how` is the way the callee keeps the address, if it does:
/// `Keep::No` (it does not), `Store` (in `s + 16`), `Cast` (as an integer in `s + 16`), `Return` (the
/// callee returns it), `Pass` (it hands it to a second callee that stores it), `Indirect` (the call
/// is through a function address).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Keep {
    No,
    Store,
    Cast,
    Return,
    Pass,
    Indirect,
}

fn slot_through_call(how: Keep) -> Module {
    let mut m = Module::default();
    let mut inner = Func::new("inner", &[IrTy::Ptr], IrTy::Void);
    let ie = inner.entry();
    let ip = inner.block_params(ie)[0];
    let c16 = inner
        .emit(ie, Op::Const(IrTy::I64, Const::Int(16)), Some(IrTy::I64))
        .unwrap();
    let ir = inner
        .emit(ie, Op::PtrAdd(ip, c16), Some(IrTy::Ptr))
        .unwrap();
    inner.emit(ie, Op::Store(ir, ip), None);
    inner.terminate(ie, Term::Return(None));
    let inner = m.add(inner);
    let ret = if how == Keep::Return {
        IrTy::Ptr
    } else {
        IrTy::Void
    };
    let mut bump = Func::new("bump", &[IrTy::Ptr], ret);
    let be = bump.entry();
    let p = bump.block_params(be)[0];
    let eight = bump
        .emit(be, Op::Const(IrTy::I64, Const::Int(8)), Some(IrTy::I64))
        .unwrap();
    let q = bump
        .emit(be, Op::PtrAdd(p, eight), Some(IrTy::Ptr))
        .unwrap();
    let w = bump
        .emit(be, Op::Load(IrTy::I64, q), Some(IrTy::I64))
        .unwrap();
    let one = bump
        .emit(be, Op::Const(IrTy::I64, Const::Int(1)), Some(IrTy::I64))
        .unwrap();
    let w1 = bump
        .emit(be, Op::Bin(BinOp::Add, w, one), Some(IrTy::I64))
        .unwrap();
    bump.emit(be, Op::Store(q, w1), None);
    match how {
        Keep::Store | Keep::Cast => {
            let sixteen = bump
                .emit(be, Op::Const(IrTy::I64, Const::Int(16)), Some(IrTy::I64))
                .unwrap();
            let r = bump
                .emit(be, Op::PtrAdd(p, sixteen), Some(IrTy::Ptr))
                .unwrap();
            if how == Keep::Store {
                bump.emit(be, Op::Store(r, p), None);
            } else {
                let n = bump
                    .emit(
                        be,
                        Op::Cast(CastKind::PtrToInt, p, IrTy::I64),
                        Some(IrTy::I64),
                    )
                    .unwrap();
                bump.emit(be, Op::Store(r, n), None);
            }
        }
        Keep::Pass => {
            bump.emit(be, Op::Call(inner, vec![p]), None);
        }
        _ => {}
    }
    bump.terminate(
        be,
        Term::Return(if how == Keep::Return { Some(p) } else { None }),
    );
    let bump = m.add(bump);
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let s = f.emit(e, Op::Slot(24, 8), Some(IrTy::Ptr)).unwrap();
    let eight = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(8)), Some(IrTy::I64))
        .unwrap();
    let q = f.emit(e, Op::PtrAdd(s, eight), Some(IrTy::Ptr)).unwrap();
    let five = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(5)), Some(IrTy::I64))
        .unwrap();
    f.emit(e, Op::Store(q, five), None);
    if how == Keep::Indirect {
        let fp = f.emit(e, Op::FuncAddr(bump), Some(IrTy::Ptr)).unwrap();
        f.emit(
            e,
            Op::CallPtr(vec![IrTy::Ptr], IrTy::Void, fp, vec![s]),
            None,
        );
    } else if how == Keep::Return {
        f.emit(e, Op::Call(bump, vec![s]), Some(IrTy::Ptr));
    } else {
        f.emit(e, Op::Call(bump, vec![s]), None);
    }
    let r = f.emit(e, Op::Load(IrTy::I64, q), Some(IrTy::I64)).unwrap();
    f.terminate(e, Term::Return(Some(r)));
    m.add(f);
    m
}

#[test]
fn a_slot_given_to_calls_is_cached_unless_a_callee_keeps_its_address() {
    for how in [
        Keep::No,
        Keep::Store,
        Keep::Cast,
        Keep::Return,
        Keep::Pass,
        Keep::Indirect,
    ] {
        let keep = how != Keep::No;
        let m = slot_through_call(how);
        let mut o = m.clone();
        cache::run(&mut o);
        assert!(verify_module(&o).is_empty(), "{}", print_module(&o));
        let main = |m: &Module| m.funcs.iter().find(|f| f.name == "main").unwrap().clone();
        let slots = count(&main(&o), |op| matches!(op, Op::Slot(..)));
        // Cached: the function has its own copy besides the real slot. Kept address: left alone.
        assert_eq!(slots, if keep { 1 } else { 2 }, "{how:?}");
        assert_eq!(run_full(&m, "main", &[]).result, Ok(Val::Int(6)));
        assert_eq!(run_full(&o, "main", &[]).result, Ok(Val::Int(6)));
        let mut full = m.clone();
        optimize(&mut full, Options::default());
        assert_eq!(run_full(&full, "main", &[]).result, Ok(Val::Int(6)));
    }
}

#[test]
fn a_loop_test_is_followed_by_its_exit_and_guards_go_last() {
    let (o, ..) = both(&fib_module(10, false));
    let fib = o.funcs.iter().find(|f| f.name == "fib").unwrap();
    // Every conditional branch has one side right after it, so the generator needs no extra jump.
    for (i, b) in fib.blocks.iter().enumerate() {
        if let Some(Term::Branch(_, t, e)) = &b.term {
            let next = BlockId(i as u32 + 1);
            assert!(
                t.block == next || e.block == next,
                "{}",
                print_func(fib, None)
            );
        }
    }
    // The slow path of the guard (the block that returns after a call) is not in the middle.
    let slow = fib
        .blocks
        .iter()
        .position(|b| {
            matches!(b.term, Some(Term::Return(_)))
                && b.insts
                    .iter()
                    .any(|&k| matches!(fib.insts[k].op, Op::Call(..)))
        })
        .unwrap();
    let last_loop_jump = fib
        .blocks
        .iter()
        .rposition(|b| matches!(&b.term, Some(Term::Branch(..))))
        .unwrap();
    assert!(slow >= last_loop_jump, "{}", print_func(fib, None));
}

#[test]
fn a_call_is_guarded_by_the_entry_test_of_the_function() {
    // fib returns `n` at once when `n < 2`: calls with such arguments are not made.
    let m = fib_module(12, false);
    assert!(peel::analyze(&m.funcs[0]).is_some());
    let (o, ..) = both(&m);
    let fib = o.funcs.iter().find(|f| f.name == "fib").unwrap();
    // A call that does not end the function sits alone in the block that the test leads to.
    let alone = fib.blocks.iter().any(|b| {
        b.insts.len() == 1
            && matches!(fib.insts[b.insts[0]].op, Op::Call(..))
            && matches!(b.term, Some(Term::Jump(_)))
    });
    assert!(alone, "{}", print_func(fib, None));
    // `main` has no such test.
    assert!(peel::analyze(&m.funcs[1]).is_none());
}

/// `var a = [1; count]` in a slot of `size` bytes, then `a[3]`; `read_first` reads the slot before the loop.
fn fill_func(count: i128, size: u32, read_first: bool) -> Func {
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let head = f.new_block(&[IrTy::I64]);
    let body = f.new_block(&[]);
    let done = f.new_block(&[]);
    let c = |f: &mut Func, b, n| {
        f.emit(b, Op::Const(IrTy::I64, Const::Int(n)), Some(IrTy::I64))
            .unwrap()
    };
    let s = f.emit(e, Op::Slot(size, 8), Some(IrTy::Ptr)).unwrap();
    let (zero, one, eight, n) = (
        c(&mut f, e, 0),
        c(&mut f, e, 1),
        c(&mut f, e, 8),
        c(&mut f, e, count),
    );
    if read_first {
        f.emit(e, Op::Load(IrTy::I64, s), Some(IrTy::I64));
    }
    f.terminate(
        e,
        Term::Jump(Target {
            block: head,
            args: vec![zero],
        }),
    );
    let i = f.block_params(head)[0];
    let lt = f
        .emit(head, Op::Cmp(CmpOp::Lt, i, n), Some(IrTy::Bool))
        .unwrap();
    f.terminate(
        head,
        Term::Branch(
            lt,
            Target {
                block: body,
                args: vec![],
            },
            Target {
                block: done,
                args: vec![],
            },
        ),
    );
    let off = f
        .emit(body, Op::Bin(BinOp::Mul, i, eight), Some(IrTy::I64))
        .unwrap();
    let p = f.emit(body, Op::PtrAdd(s, off), Some(IrTy::Ptr)).unwrap();
    f.emit(body, Op::Store(p, one), None);
    let next = f
        .emit(body, Op::Bin(BinOp::Add, i, one), Some(IrTy::I64))
        .unwrap();
    f.terminate(
        body,
        Term::Jump(Target {
            block: head,
            args: vec![next],
        }),
    );
    let at = c(&mut f, done, 24);
    let q = f.emit(done, Op::PtrAdd(s, at), Some(IrTy::Ptr)).unwrap();
    let r = f
        .emit(done, Op::Load(IrTy::I64, q), Some(IrTy::I64))
        .unwrap();
    f.terminate(done, Term::Return(Some(r)));
    f
}

#[test]
fn a_slot_a_loop_fills_to_the_end_needs_no_clearing() {
    let set = |count, size, read_first| filled_slots(&fill_func(count, size, read_first)).len();
    assert_eq!(set(1000, 8000, false), 1);
    // Not the whole slot, a read first, a small slot: all cleared as before.
    assert_eq!(set(999, 8000, false), 0);
    assert_eq!(set(1000, 8000, true), 0);
    assert_eq!(set(10, 80, false), 0);
}

#[test]
fn a_loop_test_moves_onto_a_counter_that_moves_with_it() {
    // i in 0..1000 with q += 2: the test reads q and i goes.
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let head = f.new_block(&[IrTy::I64, IrTy::I64]);
    let body = f.new_block(&[]);
    let done = f.new_block(&[]);
    let konst = |f: &mut Func, b, v: i128| {
        f.emit(b, Op::Const(IrTy::I64, Const::Int(v)), Some(IrTy::I64))
            .unwrap()
    };
    let to = |b, args| Target { block: b, args };
    let (z0, z1) = (konst(&mut f, e, 0), konst(&mut f, e, 5));
    f.terminate(e, Term::Jump(to(head, vec![z0, z1])));
    let (i, q) = (f.block_params(head)[0], f.block_params(head)[1]);
    let n = konst(&mut f, head, 1000);
    let c = f
        .emit(head, Op::Cmp(CmpOp::Lt, i, n), Some(IrTy::Bool))
        .unwrap();
    f.terminate(head, Term::Branch(c, to(body, vec![]), to(done, vec![])));
    let (one, two) = (konst(&mut f, body, 1), konst(&mut f, body, 2));
    let i2 = f
        .emit(body, Op::Bin(BinOp::Add, i, one), Some(IrTy::I64))
        .unwrap();
    let q2 = f
        .emit(body, Op::Bin(BinOp::Add, q, two), Some(IrTy::I64))
        .unwrap();
    f.terminate(body, Term::Jump(to(head, vec![i2, q2])));
    f.terminate(done, Term::Return(Some(q)));
    assert!(ivtest::run(&mut f));
    dce::run(&mut f);
    assert!(verify_func(&f).is_empty(), "{}", print_func(&f, None));
    // One counter is left, and the limit is 5 + 2 * 1000.
    assert_eq!(f.block_params(head).len(), 1, "{}", print_func(&f, None));
    let limit = f
        .insts
        .iter()
        .any(|i| matches!(i.op, Op::Const(_, Const::Int(2005))));
    assert!(limit, "{}", print_func(&f, None));
}

#[test]
fn a_copy_at_an_offset_between_two_slots_is_split() {
    // The payload of one result moved into another (what `?` does): copy 8 bytes from a+8 to b+8.
    let mut f = Func::new("main", &[IrTy::I64], IrTy::I64);
    let e = f.entry();
    let x = f.block_params(e)[0];
    let a = f.emit(e, Op::Slot(16, 8), Some(IrTy::Ptr)).unwrap();
    let b = f.emit(e, Op::Slot(16, 8), Some(IrTy::Ptr)).unwrap();
    let eight = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(8)), Some(IrTy::I64))
        .unwrap();
    let a8 = f.emit(e, Op::PtrAdd(a, eight), Some(IrTy::Ptr)).unwrap();
    let b8 = f.emit(e, Op::PtrAdd(b, eight), Some(IrTy::Ptr)).unwrap();
    f.emit(e, Op::Store(a8, x), None);
    f.emit(e, Op::MemCopy(b8, a8, eight), None);
    let y = f.emit(e, Op::Load(IrTy::I64, b8), Some(IrTy::I64)).unwrap();
    f.terminate(e, Term::Return(Some(y)));
    let mut g = f.clone();
    assert!(split::run(&mut g));
    assert_eq!(count(&g, |o| matches!(o, Op::MemCopy(..))), 0);
    optimize_func(&mut g);
    assert_eq!(count(&g, |o| matches!(o, Op::Slot(..))), 0);
    let (m, n) = (module_of(f), module_of(g));
    for p in [5u128, 0, 77] {
        let a = [Val::Int(p)];
        assert_eq!(
            run_full(&m, "main", &a).result,
            run_full(&n, "main", &a).result
        );
    }
}

#[test]
fn integers_of_two_widths_at_one_offset_share_a_piece() {
    // A tagged payload: the tag says whether the 8 bytes at offset 8 hold an i64 or a single byte.
    let mut f = Func::new("main", &[IrTy::I64], IrTy::I64);
    let e = f.entry();
    let x = f.block_params(e)[0];
    let s = f.emit(e, Op::Slot(16, 8), Some(IrTy::Ptr)).unwrap();
    let eight = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(8)), Some(IrTy::I64))
        .unwrap();
    let s8 = f.emit(e, Op::PtrAdd(s, eight), Some(IrTy::Ptr)).unwrap();
    let (ok, bad, join) = (f.new_block(&[]), f.new_block(&[]), f.new_block(&[]));
    let zero = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(0)), Some(IrTy::I64))
        .unwrap();
    let c = f
        .emit(e, Op::Cmp(CmpOp::Eq, x, zero), Some(IrTy::Bool))
        .unwrap();
    f.terminate(
        e,
        Term::Branch(
            c,
            Target {
                block: bad,
                args: vec![],
            },
            Target {
                block: ok,
                args: vec![],
            },
        ),
    );
    f.emit(ok, Op::Store(s8, x), None);
    f.terminate(
        ok,
        Term::Jump(Target {
            block: join,
            args: vec![],
        }),
    );
    let one = f
        .emit(bad, Op::Const(IrTy::I8, Const::Int(1)), Some(IrTy::I8))
        .unwrap();
    f.emit(bad, Op::Store(s8, one), None);
    f.terminate(
        bad,
        Term::Jump(Target {
            block: join,
            args: vec![],
        }),
    );
    let y = f
        .emit(join, Op::Load(IrTy::I64, s8), Some(IrTy::I64))
        .unwrap();
    f.terminate(join, Term::Return(Some(y)));
    let mut g = f.clone();
    assert!(split::run(&mut g));
    optimize_func(&mut g);
    assert_eq!(count(&g, |o| matches!(o, Op::Slot(..))), 0);
    let (m, n) = (module_of(f), module_of(g));
    for p in [5u128, 0, 77] {
        let a = [Val::Int(p)];
        assert_eq!(
            run_full(&m, "main", &a).result,
            run_full(&n, "main", &a).result
        );
    }
}

#[test]
fn a_signed_comparison_of_small_values_is_decided() {
    // main(x): a = (x & 255) + 1 (checked); return a < 1000 ? a : 0
    let mut f = Func::new("main", &[IrTy::I64], IrTy::I64);
    let e = f.entry();
    let x = f.block_params(e)[0];
    let mask = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(255)), Some(IrTy::I64))
        .unwrap();
    let small = f
        .emit(e, Op::Bin(BinOp::And, x, mask), Some(IrTy::I64))
        .unwrap();
    let one = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(1)), Some(IrTy::I64))
        .unwrap();
    let a = f
        .emit(
            e,
            Op::Checked(BinOp::Add, true, small, one),
            Some(IrTy::I64),
        )
        .unwrap();
    let limit = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(1000)), Some(IrTy::I64))
        .unwrap();
    let c = f
        .emit(e, Op::Cmp(CmpOp::Lt, a, limit), Some(IrTy::Bool))
        .unwrap();
    let zero = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(0)), Some(IrTy::I64))
        .unwrap();
    let r = f.emit(e, Op::Select(c, a, zero), Some(IrTy::I64)).unwrap();
    f.terminate(e, Term::Return(Some(r)));
    assert!(ranges::run(&mut f));
    assert!(f
        .insts
        .iter()
        .any(|i| matches!(i.op, Op::Const(IrTy::Bool, Const::Bool(true)))));
}

#[test]
fn a_local_heap_block_moves_to_the_stack() {
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let n = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(24)), Some(IrTy::I64))
        .unwrap();
    let p = f.emit(e, Op::Alloc(n), Some(IrTy::Ptr)).unwrap();
    let c = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(7)), Some(IrTy::I64))
        .unwrap();
    let eight = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(8)), Some(IrTy::I64))
        .unwrap();
    let q = f.emit(e, Op::PtrAdd(p, eight), Some(IrTy::Ptr)).unwrap();
    f.emit(e, Op::Store(q, c), None);
    let x = f.emit(e, Op::Load(IrTy::I64, q), Some(IrTy::I64)).unwrap();
    f.emit(e, Op::Free(p, 0), None);
    f.terminate(e, Term::Return(Some(x)));
    let (o, before, after) = both(&module_of(f));
    assert_eq!((before, after), (Val::int(7), Val::int(7)));
    assert_eq!(
        count(&o.funcs[0], |op| matches!(op, Op::Alloc(_) | Op::Free(..))),
        0
    );
}

#[test]
fn a_heap_block_that_leaves_the_function_stays_on_the_heap() {
    let mut f = Func::new("main", &[], IrTy::Ptr);
    let e = f.entry();
    let n = f
        .emit(e, Op::Const(IrTy::I64, Const::Int(24)), Some(IrTy::I64))
        .unwrap();
    let p = f.emit(e, Op::Alloc(n), Some(IrTy::Ptr)).unwrap();
    f.terminate(e, Term::Return(Some(p)));
    let mut o = module_of(f);
    optimize(&mut o, Options::default());
    assert_eq!(count(&o.funcs[0], |op| matches!(op, Op::Alloc(_))), 1);
}

#[test]
fn a_chain_of_single_calls_does_not_become_one_huge_function() {
    // Each function has one caller, so without a limit they would all end up in the first, and the
    // passes take time with the square of its size (a TLS server once took over ten minutes).
    let funcs = (0..200u32).map(|i| {
        let name = format!("f{i}");
        let mut f = Func::new(&name, &[IrTy::I64], IrTy::I64);
        let e = f.entry();
        let mut x = f.block_params(e)[0];
        for _ in 0..100 {
            x = f
                .emit(e, Op::Bin(BinOp::Mul, x, x), Some(IrTy::I64))
                .unwrap();
        }
        if i < 199 {
            x = f
                .emit(e, Op::Call(FuncId(i + 1), vec![x]), Some(IrTy::I64))
                .unwrap();
        }
        f.terminate(e, Term::Return(Some(x)));
        f
    });
    let mut m = Module {
        funcs: funcs.collect(),
        ..Default::default()
    };
    super::inline::run(&mut m);
    let size = |f: &Func| f.blocks.iter().map(|b| b.insts.len()).sum::<usize>();
    let biggest = m.funcs.iter().map(size).max().unwrap();
    assert!(biggest < 9000, "{biggest} instructions in one function");
    assert!(biggest > 7000, "{biggest}: nothing was inlined");
}

/// One long function: thousands of `if`s in a row, each repeating one address. The passes that
/// run on it used to take time quadratic or worse in its length (minutes here), so the budget is
/// far above what they need now.
#[test]
fn a_long_function_is_simplified_in_reasonable_time() {
    const N: usize = 20_000;
    let mut f = Func::new("main", &[], IrTy::I64);
    let e = f.entry();
    let int = |f: &mut Func, b, n| {
        f.emit(b, Op::Const(IrTy::I64, Const::Int(n)), Some(IrTy::I64))
            .unwrap()
    };
    let to = |block| Target {
        block,
        args: vec![],
    };
    let slot = f.emit(e, Op::Slot(16, 8), Some(IrTy::Ptr)).unwrap();
    let mut at = e;
    for i in 0..N {
        let (then, join, empty) = (f.new_block(&[]), f.new_block(&[]), f.new_block(&[]));
        let v = int(&mut f, at, i as i128);
        let one = int(&mut f, at, 1);
        let next = f
            .emit(at, Op::Bin(BinOp::Add, v, one), Some(IrTy::I64))
            .unwrap();
        let odd = f
            .emit(at, Op::Cmp(CmpOp::Lt, next, v), Some(IrTy::Bool))
            .unwrap();
        f.terminate(at, Term::Branch(odd, to(then), to(empty)));
        let eight = int(&mut f, then, 8);
        let second = f
            .emit(then, Op::PtrAdd(slot, eight), Some(IrTy::Ptr))
            .unwrap();
        f.emit(then, Op::Store(second, v), None);
        f.terminate(then, Term::Jump(to(join)));
        f.terminate(empty, Term::Jump(to(join)));
        // A block that only the one before it reaches, to be merged into it.
        let after = f.new_block(&[]);
        f.terminate(join, Term::Jump(to(after)));
        at = after;
    }
    let r = int(&mut f, at, 0);
    f.terminate(at, Term::Return(Some(r)));
    let start = std::time::Instant::now();
    cfg::run(&mut f);
    cse::run(&mut f);
    undo::run(&mut f);
    assert!(start.elapsed().as_secs() < 30, "{:?}", start.elapsed());
    let m = module_of(f);
    assert_eq!(run_full(&m, "main", &[]).result.ok(), Some(Val::int(0)));
}

/// The zero a promoted slot starts from is well formed for every type a slot can hold, vectors
/// and floats included, and a read before any write sees it on both targets.
#[test]
fn every_slot_type_starts_from_a_zero_of_its_own() {
    for ty in [
        IrTy::I8,
        IrTy::Int(16),
        IrTy::I32,
        IrTy::I64,
        IrTy::F32,
        IrTy::F64,
        IrTy::Bool,
        IrTy::Ptr,
        IrTy::V2I64,
    ] {
        let mut f = Func::new("main", &[], IrTy::I64);
        let e = f.entry();
        let s = f
            .emit(e, Op::Slot(ty.size(), ty.size()), Some(IrTy::Ptr))
            .unwrap();
        let out = f.emit(e, Op::Slot(16, 16), Some(IrTy::Ptr)).unwrap();
        let v = f.emit(e, Op::Load(ty, s), Some(ty)).unwrap();
        // Through a second slot kept in memory, to read the bytes of the zero back.
        f.emit(e, Op::Store(out, v), None);
        let r = f.emit(e, Op::Load(IrTy::I8, out), Some(IrTy::I8)).unwrap();
        let r = f
            .emit(e, Op::Cast(CastKind::ZExt, r, IrTy::I64), Some(IrTy::I64))
            .unwrap();
        f.terminate(e, Term::Return(Some(r)));
        let mut promoted = f.clone();
        assert!(promote::run(&mut promoted), "{ty:?}");
        let m = module_of(promoted);
        let errors = verify_module(&m);
        assert!(
            errors.is_empty(),
            "{ty:?}: {errors:?}\n{}",
            print_module(&m)
        );
        assert_eq!(run_full(&m, "main", &[]).result.ok(), Some(Val::int(0)));
        both(&module_of(f));
    }
}
