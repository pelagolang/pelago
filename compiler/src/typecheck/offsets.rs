//! `offsetOf<T>("field")` of `std.ffi`: where a field starts, known while compiling.
//!
//! The name has to be a plain text literal and `T` a struct that has a field of that name which the
//! caller may see. A bit field has no offset, as in C. `T` is looked at once types are inferred.

use super::*;

#[derive(Clone)]
pub(super) struct PendingOffset {
    file: ModuleId,
    scope: usize,
    span: Span,
    of: Ty,
    field: String,
}

impl<'p> Checker<'p> {
    pub(crate) fn is_ffi_def(&self, d: DefId) -> bool {
        self.def(d).file.is_some_and(|f| {
            let m = self.program.module(f);
            m.path == "ffi" && self.program.package(m.package).name == "std"
        })
    }

    pub(super) fn note_offset_of(&mut self, e: &'p Expr, of: Option<Ty>) {
        let src = &self.program.module(self.file).src;
        let ExprKind::Call { args, .. } = &e.kind else {
            return;
        };
        let field = match args.first().map(|a| &a.value.kind) {
            Some(ExprKind::Str(parts)) => match parts.as_slice() {
                [StrPart::Text(s)] => Some(src[s.start as usize..s.end as usize].to_string()),
                _ => None,
            },
            _ => None,
        };
        let Some(field) = field else {
            self.err(
                Code::NotAtCompileTime,
                e.span,
                "`offsetOf` takes the field's name as a plain text literal",
            );
            return;
        };
        let Some(of) = of else {
            return;
        };
        self.pending_offsets.push(PendingOffset {
            file: self.file,
            scope: self.scope,
            span: e.span,
            of,
            field,
        });
    }

    pub(super) fn flush_offsets(&mut self) {
        let (file, scope) = (self.file, self.scope);
        for p in std::mem::take(&mut self.pending_offsets) {
            self.file = p.file;
            self.scope = p.scope;
            self.check_offset_of(&p);
        }
        self.file = file;
        self.scope = scope;
    }

    fn check_offset_of(&mut self, p: &PendingOffset) {
        let of = self.tt.zonk(p.of);
        let (def, args) = match self.kind_of(of) {
            TyKind::Adt(d, a) if self.def(d).kind == DefKind::Struct => (d, a),
            TyKind::Unknown => return,
            _ => {
                let shown = self.show(of);
                self.err(
                    Code::TypeMismatch,
                    p.span,
                    format!("`offsetOf` takes a struct that is written out, not `{shown}`"),
                );
                return;
            }
        };
        let name = &p.field;
        let owner = self.def(def).name.clone();
        if self.find_field(def, &args, name, p.span).is_none() {
            self.err(
                Code::UnknownField,
                p.span,
                format!("`{owner}` has no field `{name}`"),
            );
        } else if self.is_bit_member(def, name) {
            self.err(
                Code::BadBitField,
                p.span,
                format!("`{name}` is a bit field, which has no offset"),
            );
        }
    }
}
