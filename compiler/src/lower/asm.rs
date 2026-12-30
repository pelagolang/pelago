//! `asm` blocks. The block is already machine code (the checker assembled it); lowering puts the
//! operands' values in a buffer, runs the block over it (`Op::Asm`) and reads the changed ones back.

use super::func::Res;
use super::Lowerer;
use crate::ast::{AsmExpr, Expr};
use crate::ir::*;

impl<'a> Lowerer<'a> {
    pub(crate) fn asm_expr(&mut self, e: &'a Expr, a: &'a AsmExpr) -> Res {
        let key = (self.f.file, e.span.start, e.span.end);
        let Some(done) = self.typed.asm.get(&key) else {
            return self.unsupported(e.span, "this `asm` block");
        };
        let count = a.operands.len();
        let Some(buf) = self.emit(
            Op::Slot(8 * count.max(1) as u32, 8),
            Some(IrTy::Ptr),
            e.span,
        ) else {
            return Res::Never;
        };
        let mut operands = Vec::new();
        // The changed ones: where the variable is, where in the buffer, and its type.
        let mut back = Vec::new();
        for (k, (o, reg)) in a.operands.iter().zip(&done.registers).enumerate() {
            let Some(t) = self.ty_of(&o.value) else {
                return self.unsupported(o.value.span, "an operand of unknown type");
            };
            let Some(ty) = self.scalar_of(t) else {
                return self.unsupported(o.value.span, "this operand");
            };
            let sp = o.value.span;
            let offset = self.konst(IrTy::I64, Const::Int(8 * k as i128), sp);
            let Some(at) = self.emit(Op::PtrAdd(buf, offset), Some(IrTy::Ptr), sp) else {
                return Res::Never;
            };
            let value = if o.changed {
                let Some(p) = self.place(&o.value) else {
                    return self.unsupported(sp, "changing this from `asm`");
                };
                back.push((p, at, ty, sp));
                let Some(v) = self.emit(Op::Load(ty, p), Some(ty), sp) else {
                    return Res::Never;
                };
                v
            } else {
                let Some(v) = self.scalar(&o.value) else {
                    return Res::Never;
                };
                v
            };
            let float = matches!(ty, IrTy::F32 | IrTy::F64);
            // A register is read as a whole: narrow integers are extended to 64 bits.
            let value = if float {
                let zero = self.konst(IrTy::I64, Const::Int(0), sp);
                self.emit(Op::Store(at, zero), None, sp);
                value
            } else if ty == IrTy::Ptr {
                value
            } else {
                let signed = self.is_signed(t);
                self.resize(value, IrTy::I64, signed, sp)
            };
            self.emit(Op::Store(at, value), None, sp);
            operands.push(AsmReg {
                reg: *reg,
                float,
                changed: o.changed,
            });
        }
        let block = AsmBlock {
            code: done.code.clone(),
            operands,
            int_used: done.int_used,
            float_used: done.float_used,
        };
        self.emit(Op::Asm(Box::new(block), buf), None, e.span);
        for (p, at, ty, sp) in back {
            let v = if ty == IrTy::Bool {
                // Whatever the block left, a `bool` is 0 or 1.
                let Some(byte) = self.emit(Op::Load(IrTy::Int(8), at), Some(IrTy::Int(8)), sp)
                else {
                    return Res::Never;
                };
                let zero = self.konst(IrTy::Int(8), Const::Int(0), sp);
                self.emit(Op::Cmp(CmpOp::Ne, byte, zero), Some(IrTy::Bool), sp)
            } else {
                self.emit(Op::Load(ty, at), Some(ty), sp)
            };
            let Some(v) = v else {
                return Res::Never;
            };
            self.emit(Op::Store(p, v), None, sp);
        }
        Res::Unit
    }
}
