//! `asm` blocks: what may be an operand, and assembling the block (see `asm/mod.rs`).

use super::{Checker, Exp};
use crate::asm::{self, Arch, At, Kind, Operand};
use crate::ast::{AsmExpr, Expr, ExprKind};
use crate::codes::Code;
use crate::span::Span;
use crate::types::{Ty, TyKind};

impl<'p> Checker<'p> {
    /// Checks the operands now; the block is assembled by `flush_asm`, once the literal types are known.
    pub(crate) fn asm_expr(&mut self, e: &'p Expr, a: &'p AsmExpr) -> Ty {
        if self.unsafe_depth == 0 {
            self.err(
                Code::UnsafeNeeded,
                e.span,
                "`asm` is unsafe: put it inside `unsafe { ... }`, or in an `unsafe fn`",
            );
        }
        if self.meta_depth > 0 {
            self.err(Code::BadAsm, e.span, "`asm` cannot run at compile time");
        }
        let types = a
            .operands
            .iter()
            .map(|o| self.check_expr(&o.value, Exp::Any))
            .collect();
        self.pending_asm.push((self.file, e, a, types));
        self.tt.void
    }

    pub(crate) fn flush_asm(&mut self) {
        let saved = self.file;
        for (file, e, a, types) in std::mem::take(&mut self.pending_asm) {
            self.file = file;
            self.assemble(e, a, &types);
        }
        self.file = saved;
    }

    fn assemble(&mut self, e: &'p Expr, a: &'p AsmExpr, types: &[Ty]) {
        let errors_before = self.diags.len();
        let mut operands = Vec::new();
        for (k, (o, t)) in a.operands.iter().zip(types).enumerate() {
            let t = self.tt.zonk(*t);
            let name = match (&o.name, &o.value.kind) {
                (Some(n), _) => self.text(n).to_string(),
                (None, ExprKind::Name(n)) => self.text(n).to_string(),
                _ => {
                    self.err(
                        Code::BadAsm,
                        o.value.span,
                        "give this operand a name: `name = value`",
                    );
                    format!("?{k}")
                }
            };
            if o.changed && (o.name.is_some() || !matches!(o.value.kind, ExprKind::Name(_))) {
                self.err(
                    Code::BadAsm,
                    o.value.span,
                    "only a variable can be changed: write `x!`",
                );
            }
            let kind = self.asm_kind(t, o.changed, o.value.span);
            if operands.iter().any(|x: &Operand| x.name == name) {
                self.err(
                    Code::BadAsm,
                    o.value.span,
                    format!("two operands are called `{name}`"),
                );
            }
            operands.push(Operand {
                name,
                pinned: o.register.map(|r| self.text(&r).to_string()),
                changed: o.changed,
                kind,
            });
        }
        let clobbers: Vec<String> = a
            .clobbers
            .iter()
            .map(|c| self.text(c).to_string())
            .collect();
        let lines: Vec<String> = a.lines.iter().map(|l| l.1.clone()).collect();
        let written = self.text(&a.arch);
        let target = self.program.target.arch.as_str();
        let Some(arch) = Arch::from_name(written) else {
            self.err(
                Code::BadAsm,
                a.arch.span,
                "the architecture of an `asm` block is `x86_64` or `aarch64`",
            );
            return;
        };
        if written != target {
            self.err(
                Code::BadAsm,
                a.arch.span,
                format!("this block is for {written} and the target is {target}: put it under `meta if target.arch == {written}`"),
            );
            return;
        }
        // Operands that are wrong already would only give a second, confusing report.
        if self.diags.len() > errors_before {
            return;
        }
        match asm::assemble(arch, &operands, &clobbers, &lines) {
            Ok(done) => {
                self.asm_blocks
                    .push((self.file, e.span.start, e.span.end, done));
            }
            Err(errors) => {
                for error in errors {
                    let span = match error.at {
                        At::Block => e.span,
                        At::Line(i) => a.lines[i].0,
                        At::Operand(i) => a.operands[i].value.span,
                        At::Clobber(i) => a.clobbers[i].span,
                    };
                    self.err(Code::BadAsm, span, error.message);
                }
            }
        }
    }

    fn asm_kind(&mut self, t: Ty, changed: bool, span: Span) -> Kind {
        match self.kind_of(t) {
            TyKind::Int(k) if k.bits() <= 64 => return Kind::Int((k.bits() / 8) as u8),
            TyKind::Bool => return Kind::Int(1),
            TyKind::Float(k) if matches!(k.bits(), 32 | 64) => {
                return Kind::Float((k.bits() / 8) as u8)
            }
            TyKind::Char if !changed => return Kind::Int(4),
            TyKind::Error => {}
            TyKind::Ptr => return Kind::Int(8),
            _ => {
                let shown = self.show(t);
                self.err(
                    Code::BadAsm,
                    span,
                    format!("a `{shown}` cannot be in a register: pass an integer, a `bool`, a float or a `ptr`"),
                );
            }
        }
        Kind::Int(8)
    }
}
