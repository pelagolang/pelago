//! Integers of one width used as another: a shift count, and `x to T` where a generic body does not know
//! the widths. The checker lets `to` through between a `T: integer` and any integer, so an instance can
//! narrow or drop a sign; it then stops like any overflow. On known types `to` only widens, and no test
//! is made.

use super::*;

impl<'a> Lowerer<'a> {
    /// Stops unless `v` (read as `signed`) is a value of the integer type `to` (signed `to_signed`).
    pub(crate) fn check_fits(
        &mut self,
        v: Value,
        signed: bool,
        to_signed: bool,
        to: IrTy,
        span: Span,
    ) {
        let (IrTy::Int(a), IrTy::Int(b)) = (self.vty(v), to) else {
            return;
        };
        let fits = if signed == to_signed {
            b >= a
        } else {
            !signed && b > a
        };
        if fits {
            return;
        }
        let from = self.vty(v);
        let max = |bits: u8, signed: bool| (1i128 << (bits - u8::from(signed))) - 1;
        if signed && to_signed {
            let lo = self.konst(from, Const::Int(-max(b, true) - 1), span);
            if let Some(bad) = self.emit(Op::Cmp(CmpOp::Lt, v, lo), Some(IrTy::Bool), span) {
                self.stop_if(bad, "arithmetic overflow");
            }
            let hi = self.konst(from, Const::Int(max(b, true)), span);
            if let Some(bad) = self.emit(Op::Cmp(CmpOp::Gt, v, hi), Some(IrTy::Bool), span) {
                self.stop_if(bad, "arithmetic overflow");
            }
        } else {
            // One unsigned comparison: a negative value reads as one above every signed maximum.
            let limit = self.konst(
                from,
                Const::Int(max(a, signed).min(max(b, to_signed))),
                span,
            );
            if let Some(bad) = self.emit(Op::Cmp(CmpOp::UGt, v, limit), Some(IrTy::Bool), span) {
                self.stop_if(bad, "arithmetic overflow");
            }
        }
    }

    /// The count of `<<` or `>>` on a value of type `ty`, for `arith`. A count wider than the value
    /// stays wide, so that `arith` tests it whole: 256 on an `int8` stops and does not shift by 0.
    pub(crate) fn shift_count(&mut self, rhs: &'a Expr, ty: IrTy) -> Option<Value> {
        let rt = self.ty_of(rhs)?;
        let IrTy::Int(bits) = ty else {
            return self.scalar(rhs);
        };
        if self.wide_of(rt).is_some() {
            return self.any_shift_count(rhs, u32::from(bits));
        }
        let signed = self.is_signed(rt);
        let v = self.scalar(rhs)?;
        match self.vty(v) {
            IrTy::Int(r) if r < bits => Some(self.resize(v, ty, signed, rhs.span)),
            _ => Some(v),
        }
    }
}
