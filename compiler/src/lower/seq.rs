//! Lists, text and printing: literals, loops over lists, joining and comparing text, `print`.
//!
//! The work is done by library functions written in the language (`rtStrPush`, `rtShowInt`, ...)
//! that the lowering calls by name.

use super::call::ArgSource;
use super::consume::LoopItem;
use super::expr::strip_parens;
use super::*;

/// The buffer `print` of one integer uses: the digits, a sign and a newline, right-aligned.
const INT_LINE: u32 = 32;

impl<'a> Lowerer<'a> {
    // ---- Calling the library by name --------------------------------------------------------------------------------

    pub(crate) fn core_fn(&mut self, name: &str) -> Option<DefId> {
        if let Some(d) = self.core_fns.get(name) {
            return Some(*d);
        }
        let found = self.fns.iter().find_map(|(d, e)| {
            let in_core = self
                .program
                .package(self.program.module(e.file).package)
                .name
                == "core";
            (in_core && self.res.def(*d).parent.is_none() && self.res.def(*d).name == name)
                .then_some(*d)
        })?;
        self.core_fns.insert(name.to_string(), found);
        Some(found)
    }

    /// Calls a library function whose parameters are all scalars; gives its result, if any.
    pub(crate) fn call_core(&mut self, name: &str, args: Vec<Value>) -> Option<Value> {
        let Some(def) = self.core_fn(name) else {
            self.unsupported(Span::new(0, 0), &format!("the library function `{name}`"));
            return None;
        };
        let fid = self.request_fn(def, &HashMap::new())?;
        let ret = self.module.funcs[fid.0 as usize].ret;
        let r = if ret == IrTy::Void { None } else { Some(ret) };
        self.emit(Op::Call(fid, args), r, Span::new(0, 0))
    }

    /// Calls a generic library function with its type arguments (in declaration order).
    pub(crate) fn call_core_g(
        &mut self,
        name: &str,
        tys: &[Ty],
        args: Vec<Value>,
    ) -> Option<Value> {
        let Some(def) = self.core_fn(name) else {
            self.unsupported(Span::new(0, 0), &format!("the library function `{name}`"));
            return None;
        };
        let gens = self
            .typed
            .fn_infos
            .get(&def)
            .map(|i| i.generics.clone())
            .unwrap_or_default();
        let map: HashMap<DefId, Ty> = gens.iter().copied().zip(tys.iter().copied()).collect();
        let fid = self.request_fn(def, &map)?;
        let ret = self.module.funcs[fid.0 as usize].ret;
        let r = if ret == IrTy::Void { None } else { Some(ret) };
        self.emit(Op::Call(fid, args), r, Span::new(0, 0))
    }

    // ---- Text ----------------------------------------------------------------------------------------------------------

    /// The bytes of a string literal part, with escapes resolved.
    pub(crate) fn unescape(&self, text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let mut cs = text.chars().peekable();
        while let Some(c) = cs.next() {
            if c != '\\' {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                continue;
            }
            match cs.next() {
                Some('n') => out.push(b'\n'),
                Some('t') => out.push(b'\t'),
                Some('r') => out.push(b'\r'),
                Some('0') => out.push(0),
                Some('u') => {
                    let mut hex = String::new();
                    if cs.peek() == Some(&'{') {
                        cs.next();
                        for h in cs.by_ref() {
                            if h == '}' {
                                break;
                            }
                            hex.push(h);
                        }
                    }
                    if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                }
                Some(c) => {
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                }
                None => out.push(b'\\'),
            }
        }
        out
    }

    /// The address and length of static bytes.
    pub(crate) fn static_bytes(&mut self, bytes: &[u8]) -> (Value, Value) {
        let d = self.module.add_data(bytes);
        let p = self
            .emit(Op::DataAddr(d), Some(IrTy::Ptr), Span::new(0, 0))
            .unwrap_or(Value(0));
        let n = self.i64c(bytes.len() as i64);
        (p, n)
    }

    pub(crate) fn push_static(&mut self, out: Value, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let (p, n) = self.static_bytes(bytes);
        self.call_core("rtStrPush", vec![out, p, n]);
    }

    pub(crate) fn string_lit(
        &mut self,
        e: &'a Expr,
        parts: &'a [StrPart],
        dst: Value,
        t: Ty,
    ) -> Res {
        let interpolated = parts.iter().any(|p| matches!(p, StrPart::Interp(..)));
        if !interpolated {
            let mut bytes = Vec::new();
            for p in parts {
                if let StrPart::Text(sp) = p {
                    bytes.extend(self.unescape(self.src_text(*sp)));
                }
            }
            let (p, n) = self.static_bytes(&bytes);
            self.store_at(dst, 0, p);
            self.store_at(dst, 8, n);
            if matches!(self.kind(t), TyKind::String) {
                let z = self.i64c(0);
                self.store_at(dst, 16, z);
            }
            return Res::Unit;
        }
        // Interpolation builds a new string piece by piece.
        let zp = self.i64c(0);
        let nullp = self
            .emit(
                Op::Cast(CastKind::IntToPtr, zp, IrTy::Ptr),
                Some(IrTy::Ptr),
                e.span,
            )
            .unwrap_or(dst);
        self.store_at(dst, 0, nullp);
        let z1 = self.i64c(0);
        self.store_at(dst, 8, z1);
        let z2 = self.i64c(0);
        self.store_at(dst, 16, z2);
        // The text so far is dropped if a part leaves early (`?`).
        let mut held = Vec::new();
        if matches!(self.kind(t), TyKind::String) {
            self.hold(&mut held, dst, t);
        }
        for p in parts {
            match p {
                StrPart::Text(sp) => {
                    let bytes = self.unescape(self.src_text(*sp));
                    self.push_static(dst, &bytes);
                }
                StrPart::Interp(x, spec) => {
                    if !self.format_expr(x, *spec, dst) {
                        self.release(&held);
                        return Res::Never;
                    }
                }
            }
        }
        self.release(&held);
        Res::Unit
    }

    /// `show_expr`, then what the format after the `:` asks for.
    pub(crate) fn format_expr(&mut self, x: &'a Expr, spec: Option<FmtSpec>, out: Value) -> bool {
        let Some(spec) = spec else {
            return self.show_expr(x, out);
        };
        let Some(t) = self.ty_of(x) else {
            return self.show_expr(x, out);
        };
        if spec.debug {
            let start = self.load_at(out, 8, IrTy::I64);
            let outer = self.f.debug;
            self.f.debug = true;
            let ok = self.show_expr(x, out);
            self.f.debug = outer;
            if ok && spec.width > 0 {
                self.fmt_pad(spec, start, 0, out);
            }
            return ok;
        }
        let number = matches!(self.kind(t), TyKind::Int(_) | TyKind::Float(_));
        let start = self.load_at(out, 8, IrTy::I64);
        match (self.kind(t), spec.radix, spec.precision) {
            (TyKind::Int(k), Some((base, upper)), _) => {
                let Some(v) = self.scalar(x) else {
                    return false;
                };
                let signed = k.signed();
                let w = self.resize(v, IrTy::I64, signed, Span::new(0, 0));
                let signed = self.i64c(i64::from(signed));
                let base = self.i64c(i64::from(base));
                let upper = self.i64c(i64::from(upper));
                self.call_core("rtFmtRadix", vec![out, w, signed, base, upper]);
            }
            (TyKind::Float(k), _, Some(digits)) => {
                let Some(v) = self.scalar(x) else {
                    return false;
                };
                let slot = self.slot_bytes(8, 8);
                let z = self.i64c(0);
                self.store_at(slot, 0, z);
                self.store_at(slot, 0, v);
                let (eb, mb) = k.format();
                let eb = self.i64c(eb as i64);
                let mb = self.i64c(mb as i64);
                let digits = self.i64c(i64::from(digits));
                self.call_core("rtFmtFixed", vec![out, slot, eb, mb, digits]);
            }
            _ => {
                if !self.show_expr(x, out) {
                    return false;
                }
                if let Some(most) = spec.precision {
                    let most = self.i64c(i64::from(most));
                    self.call_core("rtFmtTruncate", vec![out, start, most]);
                }
            }
        }
        if spec.width > 0 || spec.plus {
            self.fmt_pad(spec, start, if number { 2 } else { 0 }, out);
        }
        true
    }

    /// Pads what was appended since `start` to the width of `spec`; `natural` is the alignment when none is given.
    fn fmt_pad(&mut self, spec: FmtSpec, start: Value, natural: i64, out: Value) {
        let width = self.i64c(i64::from(spec.width));
        let fill = self.i64c(i64::from(u32::from(spec.fill)));
        let align = match spec.align {
            Some(Align::Left) => 0,
            Some(Align::Center) => 1,
            Some(Align::Right) => 2,
            None => natural,
        };
        let align = self.i64c(align);
        let flags = self.i64c(i64::from(spec.plus) + 2 * i64::from(spec.zero));
        self.call_core("rtFmtPad", vec![out, start, width, fill, align, flags]);
    }

    pub(crate) fn show_kind(&self) -> GlueKind {
        if self.f.debug {
            GlueKind::Debug
        } else {
            GlueKind::Show
        }
    }

    /// Appends the text of an expression's value to the string at `out`.
    pub(crate) fn show_expr(&mut self, x: &'a Expr, out: Value) -> bool {
        let Some(t) = self.ty_of(x) else {
            self.unsupported(x.span, "printing a value of unknown type");
            return false;
        };
        match self.repr(t) {
            Repr::Scalar(_) => {
                let Some(v) = self.scalar(x) else {
                    return false;
                };
                if self.f.debug {
                    let slot = self.slot_for(t);
                    self.store_at(slot, 0, v);
                    return self.show_at(slot, t, out, true);
                }
                self.show_scalar(v, t, out)
            }
            Repr::Mem(_) => {
                let Res::Val(p) = self.expr(x) else {
                    return false;
                };
                self.show_at(p, t, out, false)
            }
            Repr::Zst => {
                self.expr(x);
                true
            }
        }
    }

    /// Appends the text of a scalar value.
    pub(crate) fn show_scalar(&mut self, v: Value, t: Ty, out: Value) -> bool {
        match self.kind(t) {
            TyKind::Int(k) => {
                let signed = k.signed();
                let w = self.resize(v, IrTy::I64, signed, Span::new(0, 0));
                let f = if signed { "rtShowInt" } else { "rtShowUInt" };
                self.call_core(f, vec![out, w]);
                true
            }
            TyKind::Float(k) => {
                let start = self.load_at(out, 8, IrTy::I64);
                // The shortest round-trip printer (`rtFloatShow`) is shared with the soft floats: the bits go
                // into a zeroed word and it is told the format (`float` is 11/52, `float32` is 8/23).
                let slot = self.slot_bytes(8, 8);
                let z = self.i64c(0);
                self.store_at(slot, 0, z);
                self.store_at(slot, 0, v);
                let (eb, mb) = k.format();
                let n = self.i64c(1);
                let eb = self.i64c(eb as i64);
                let mb = self.i64c(mb as i64);
                self.call_core("rtFloatShow", vec![out, slot, n, eb, mb]);
                if self.f.debug {
                    self.call_core("rtDebugFloat", vec![out, start]);
                }
                true
            }
            TyKind::Bool => {
                self.call_core("rtShowBool", vec![out, v]);
                true
            }
            TyKind::Char => {
                self.call_core("rtPushChar", vec![out, v]);
                true
            }
            _ => {
                // Boxes, objects and raw pointers go through the glue (they need an address).
                let slot = self.slot_for(t);
                self.store_scalar_ty(slot, v);
                self.show_at(slot, t, out, false)
            }
        }
    }

    /// Appends the text of the value at `p` (a scalar is loaded). `quoted` wraps text in quotes, as
    /// inside a list.
    pub(crate) fn show_at(&mut self, p: Value, t: Ty, out: Value, quoted: bool) -> bool {
        if let Some((n, signed)) = self.wide_of(t) {
            return self.wide_show(p, n, signed, out);
        }
        if let Some(k) = self.soft_of(t) {
            let start = self.load_at(out, 8, IrTy::I64);
            let ok = self.soft_show(p, k, out);
            if ok && self.f.debug {
                self.call_core("rtDebugFloat", vec![out, start]);
            }
            return ok;
        }
        match self.kind(t) {
            TyKind::String | TyKind::Str if self.f.debug => {
                let start = self.load_at(out, 8, IrTy::I64);
                let d = self.load_at(p, 0, IrTy::Ptr);
                let n = self.load_at(p, 8, IrTy::I64);
                self.call_core("rtStrPush", vec![out, d, n]);
                let quote = self.i64c(i64::from(b'"'));
                self.call_core("rtDebugQuote", vec![out, start, quote]);
                true
            }
            TyKind::Char if self.f.debug => {
                let start = self.load_at(out, 8, IrTy::I64);
                let c = self.load_at(p, 0, IrTy::Int(32));
                self.call_core("rtPushChar", vec![out, c]);
                let quote = self.i64c(i64::from(b'\''));
                self.call_core("rtDebugQuote", vec![out, start, quote]);
                true
            }
            TyKind::String | TyKind::Str => {
                if quoted {
                    self.push_static(out, b"\"");
                }
                let d = self.load_at(p, 0, IrTy::Ptr);
                let n = self.load_at(p, 8, IrTy::I64);
                self.call_core("rtStrPush", vec![out, d, n]);
                if quoted {
                    self.push_static(out, b"\"");
                }
                true
            }
            TyKind::Char if quoted => {
                self.push_static(out, b"'");
                let c = self.load_at(p, 0, IrTy::Int(32));
                self.call_core("rtPushChar", vec![out, c]);
                self.push_static(out, b"'");
                true
            }
            TyKind::Int(_) | TyKind::Float(_) | TyKind::Bool | TyKind::Char => {
                let s = self.scalar_of(t).unwrap_or(IrTy::I64);
                let v = self.load_at(p, 0, s);
                self.show_scalar(v, t, out)
            }
            TyKind::Void | TyKind::Never => {
                self.push_static(out, b"()");
                true
            }
            _ => match self.glue_fn(self.show_kind(), t) {
                Some(g) => {
                    self.emit(Op::Call(g, vec![p, out]), None, Span::new(0, 0));
                    true
                }
                None => {
                    self.unsupported(Span::new(0, 0), "printing this type");
                    false
                }
            },
        }
    }

    pub(crate) fn print_call(&mut self, e: &'a Expr, args: &'a [Arg]) -> Res {
        if let [a] = args {
            if let Some(res) = self.print_int_line(e, &a.value) {
                return res;
            }
        }
        if let Some(res) = self.print_texts(e, args) {
            return res;
        }
        // Each value is shown into one line.
        let line = self.slot_bytes(24, 8);
        let z = self.i64c(0);
        let nullp = self
            .emit(
                Op::Cast(CastKind::IntToPtr, z, IrTy::Ptr),
                Some(IrTy::Ptr),
                e.span,
            )
            .unwrap_or(line);
        self.store_at(line, 0, nullp);
        let z1 = self.i64c(0);
        self.store_at(line, 8, z1);
        let z2 = self.i64c(0);
        self.store_at(line, 16, z2);
        let string = self.types.string;
        self.own(line, string, false);
        for (i, a) in args.iter().enumerate() {
            if i > 0 {
                self.push_static(line, b" ");
            }
            if !self.show_expr(&a.value, line) {
                return Res::Never;
            }
        }
        self.push_static(line, b"\n");
        let d = self.load_at(line, 0, IrTy::Ptr);
        let n = self.load_at(line, 8, IrTy::I64);
        self.emit(Op::Print(d, n), None, e.span);
        Res::Unit
    }

    /// `print` of text values only (`string` or `str`): every value is evaluated, then each is written
    /// as it is, with a space between and a newline at the end, so the line needs no temporary string
    /// (and a program that only prints text needs no allocator in its executable). `None` when any
    /// argument is another type.
    fn print_texts(&mut self, e: &'a Expr, args: &'a [Arg]) -> Option<Res> {
        for a in args {
            let t = self.ty_of(&a.value)?;
            if !matches!(self.kind(t), TyKind::String | TyKind::Str)
                || !matches!(self.repr(t), Repr::Mem(_))
            {
                return None;
            }
        }
        let mut parts = Vec::new();
        for a in args {
            let Res::Val(p) = self.expr(&a.value) else {
                return Some(Res::Never);
            };
            let d = self.load_at(p, 0, IrTy::Ptr);
            let n = self.load_at(p, 8, IrTy::I64);
            parts.push((d, n));
        }
        for (i, (d, n)) in parts.into_iter().enumerate() {
            if i > 0 {
                self.print_static(b" ");
            }
            self.emit(Op::Print(d, n), None, e.span);
        }
        self.print_newline();
        Some(Res::Unit)
    }

    /// `print(n)` of one integer: the digits are made in a buffer on the stack and printed, so the
    /// program needs no heap for it (and no allocator in its executable). `None` for other values.
    fn print_int_line(&mut self, e: &'a Expr, x: &'a Expr) -> Option<Res> {
        let t = self.ty_of(x)?;
        let k = match self.kind(t) {
            TyKind::Int(k) if k.words() == 0 => k,
            _ => return None,
        };
        let Some(v) = self.scalar(x) else {
            return Some(Res::Never);
        };
        let w = self.resize(v, IrTy::I64, k.signed(), Span::new(0, 0));
        let buf = self.slot_bytes(INT_LINE, 8);
        let f = if k.signed() {
            "rtFmtIntLine"
        } else {
            "rtFmtUIntLine"
        };
        let at = self.call_core(f, vec![buf, w])?;
        let d = self
            .emit(Op::PtrAdd(buf, at), Some(IrTy::Ptr), e.span)
            .unwrap_or(buf);
        let size = self.i64c(INT_LINE as i64);
        let n = self.emit(Op::Bin(BinOp::Sub, size, at), Some(IrTy::I64), e.span)?;
        self.emit(Op::Print(d, n), None, e.span);
        Some(Res::Unit)
    }

    pub(crate) fn concat(&mut self, e: &'a Expr, l: &'a Expr, r: &'a Expr, dst: Value) -> Res {
        let _ = e;
        let Res::Val(a) = self.expr(l) else {
            return Res::Never;
        };
        let Res::Val(b) = self.expr(r) else {
            return Res::Never;
        };
        self.call_core("rtStrConcat", vec![dst, a, b]);
        Res::Unit
    }

    /// `s = s + a + b`, where `s` is a local string and the operands are simple, is `s += a; s += b`:
    /// appending in place keeps the buffer's spare capacity, where a fresh copy per round makes a loop
    /// quadratic (and, for big strings, one `mmap` and `munmap` per round). `None` when the pattern
    /// does not apply and the ordinary assignment should run.
    ///
    /// The operands must not read `s` and must not run code that could change it, so each is limited to
    /// literals, other names, fields, indexing, operators and `#(...)` parts made of the same.
    pub(crate) fn append_chain(
        &mut self,
        p: Value,
        lhs: &'a Expr,
        rhs: &'a Expr,
        lt: Ty,
    ) -> Option<Res> {
        use super::expr::strip_parens;
        if !matches!(self.kind(lt), TyKind::String) {
            return None;
        }
        let (def, path) = self.place_path(lhs)?;
        if !self.f.locals.contains_key(&def) {
            return None;
        }
        // Flatten `((s + a) + b)` into the operands `a`, `b`.
        let mut ops: Vec<&'a Expr> = Vec::new();
        let mut cur = strip_parens(rhs);
        while let ExprKind::Binary {
            op: Punct::Plus,
            lhs: l,
            rhs: r,
        } = &cur.kind
        {
            ops.push(r);
            cur = strip_parens(l);
        }
        if ops.is_empty() || self.place_path(cur) != Some((def, path.clone())) {
            return None;
        }
        ops.reverse();
        for o in &ops {
            let ot = self.ty_of(o)?;
            if !self.is_text(ot) || !self.simple_operand(o, def, &path) {
                return None;
            }
        }
        for o in ops {
            let Res::Val(b) = self.expr(o) else {
                return Some(Res::Never);
            };
            let d = self.load_at(b, 0, IrTy::Ptr);
            let n = self.load_at(b, 8, IrTy::I64);
            self.call_core("rtStrPush", vec![p, d, n]);
        }
        Some(Res::Unit)
    }

    /// The variable and the field names `e` spells out, for `s` and `s.a.b`.
    fn place_path(&self, e: &Expr) -> Option<(DefId, Vec<String>)> {
        use super::expr::strip_parens;
        match &strip_parens(e).kind {
            ExprKind::Name(id) => Some((self.res.use_at(self.f.file, id.span.start)?, Vec::new())),
            ExprKind::Field {
                base,
                name,
                optional: false,
            } => {
                let (d, mut p) = self.place_path(base)?;
                p.push(self.src_text(name.span).to_string());
                Some((d, p))
            }
            _ => None,
        }
    }

    /// Does `e` avoid the place `def.path` (and anything inside or around it), and any closure or
    /// assignment? Calls are allowed when they name a plain function and pass plain values.
    fn simple_operand(&self, e: &Expr, def: DefId, path: &[String]) -> bool {
        use super::expr::strip_parens;
        if let Some((d, p)) = self.place_path(e) {
            let n = p.len().min(path.len());
            return d != def || p[..n] != path[..n];
        }
        match &strip_parens(e).kind {
            ExprKind::Int | ExprKind::Float | ExprKind::Char | ExprKind::Bool(_) => true,
            ExprKind::Str(parts) => parts.iter().all(|part| match part {
                StrPart::Text(_) => true,
                StrPart::Interp(x, _) => self.simple_operand(x, def, path),
            }),
            ExprKind::Field { base, .. } | ExprKind::TupleIndex { base, .. } => {
                self.simple_operand(base, def, path)
            }
            ExprKind::Index { base, index } => {
                self.simple_operand(base, def, path) && self.simple_operand(index, def, path)
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.simple_operand(lhs, def, path) && self.simple_operand(rhs, def, path)
            }
            ExprKind::Unary { operand, .. } => self.simple_operand(operand, def, path),
            ExprKind::Call {
                callee,
                args,
                mark: CallMark::None,
            } => {
                let ExprKind::Name(id) = &strip_parens(callee).kind else {
                    return false;
                };
                let Some(d) = self.res.use_at(self.f.file, id.span.start) else {
                    return false;
                };
                !self.f.locals.contains_key(&d)
                    && args.iter().all(|a| {
                        a.mode.is_none() && !a.spread && self.simple_operand(&a.value, def, path)
                    })
            }
            _ => false,
        }
    }

    /// `s += text`
    pub(crate) fn append_assign(
        &mut self,
        e: &'a Expr,
        op: Punct,
        p: Value,
        t: Ty,
        rhs: &'a Expr,
    ) -> Res {
        if op == Punct::PlusEq && matches!(self.kind(t), TyKind::String) {
            let Res::Val(b) = self.expr(rhs) else {
                return Res::Never;
            };
            let d = self.load_at(b, 0, IrTy::Ptr);
            let n = self.load_at(b, 8, IrTy::I64);
            self.call_core("rtStrPush", vec![p, d, n]);
            return Res::Unit;
        }
        self.unsupported(e.span, "this assignment")
    }

    /// Is the text at `ptr` equal to a literal? (For patterns.)
    pub(crate) fn text_equals_literal(
        &mut self,
        ptr: Value,
        ty: Ty,
        lit: &'a Expr,
    ) -> Option<Value> {
        let _ = ty;
        let Res::Val(l) = self.expr(lit) else {
            return None;
        };
        self.call_core("rtStrEq", vec![ptr, l])
    }

    // ---- Comparison of memory values ----------------------------------------------------------------------------------------

    pub(crate) fn compare_mem(
        &mut self,
        e: &'a Expr,
        op: Punct,
        lhs: &'a Expr,
        rhs: &'a Expr,
        lt: Ty,
    ) -> Res {
        // The right side may need converting to the left's type (a value into an option).
        let rt = self.ty_of(rhs).unwrap_or(lt);
        let Some(a) = self.operand_addr(lhs, lt) else {
            return Res::Never;
        };
        let b = if rt == lt || self.is_text(rt) && self.is_text(lt) {
            match self.operand_addr(rhs, rt) {
                Some(b) => b,
                _ => return Res::Never,
            }
        } else {
            let tmp = self.slot_for(lt);
            if let Res::Never = self.into(rhs, tmp, lt) {
                return Res::Never;
            }
            self.own(tmp, lt, false);
            tmp
        };
        let ordering = !matches!(op, Punct::EqEq | Punct::NotEq);
        let text = self.is_text(lt);
        let cmp_val = if ordering || text && false {
            None
        } else {
            Some(())
        };
        let _ = cmp_val;
        if !ordering {
            let eq = if text {
                self.call_core("rtStrEq", vec![a, b])
            } else {
                match self.glue_fn(GlueKind::Eq, lt) {
                    Some(g) => self.emit(Op::Call(g, vec![a, b]), Some(IrTy::Bool), e.span),
                    None => return self.unsupported(e.span, "comparing this type"),
                }
            };
            let Some(eq) = eq else { return Res::Never };
            if op == Punct::NotEq {
                return self.wrap(Op::Not(eq), IrTy::Bool, e.span);
            }
            return Res::Val(eq);
        }
        let c = if text {
            self.call_core("rtStrCmp", vec![a, b])
        } else {
            match self.glue_fn(GlueKind::Cmp, lt) {
                Some(g) => self.emit(Op::Call(g, vec![a, b]), Some(IrTy::I64), e.span),
                None => return self.unsupported(e.span, "ordering this type"),
            }
        };
        let Some(c) = c else { return Res::Never };
        let zero = self.i64c(0);
        let o = match op {
            Punct::Lt => CmpOp::Lt,
            Punct::LtEq => CmpOp::Le,
            Punct::Gt => CmpOp::Gt,
            _ => CmpOp::Ge,
        };
        self.wrap(Op::Cmp(o, c, zero), IrTy::Bool, e.span)
    }

    /// The address of an operand's value; a scalar (a box) is first stored in a temporary.
    pub(crate) fn operand_addr(&mut self, e: &'a Expr, t: Ty) -> Option<Value> {
        if let Repr::Scalar(_) = self.repr(t) {
            let v = self.scalar(e)?;
            let slot = self.slot_for(t);
            self.store_scalar_ty(slot, v);
            return Some(slot);
        }
        match self.expr(e) {
            Res::Val(p) => Some(p),
            _ => None,
        }
    }

    pub(crate) fn is_text(&self, t: Ty) -> bool {
        matches!(self.types.kind_of(t), TyKind::String | TyKind::Str)
    }

    // ---- Lists ----------------------------------------------------------------------------------------------------------------------

    pub(crate) fn list_lit(
        &mut self,
        e: &'a Expr,
        items: &'a [ListItem],
        dst: Value,
        t: Ty,
    ) -> Res {
        let t = self.through_lanes(t);
        if let TyKind::Array(elem, _) = self.kind(t) {
            let esize = self.layout(elem).size;
            return self.building(|s, held| {
                for (i, it) in items.iter().enumerate() {
                    let p = s.addr(dst, i as u32 * esize);
                    if let Res::Never = s.into(&it.value, p, elem) {
                        return Res::Never;
                    }
                    s.hold(held, p, elem);
                }
                Res::Unit
            });
        }
        let elem = match self.kind(t) {
            TyKind::List(x) | TyKind::Iter(x) => x,
            _ => return self.unsupported(e.span, "a list literal of this type"),
        };
        if items.iter().any(|i| i.spread) {
            return self.list_with_spreads(e, items, dst, t, elem);
        }
        let exprs: Vec<&'a Expr> = items.iter().map(|i| &i.value).collect();
        self.list_from(e.span, &exprs, dst, t)
    }

    /// A list of exactly these values.
    pub(crate) fn list_from(&mut self, span: Span, items: &[&'a Expr], dst: Value, t: Ty) -> Res {
        let elem = match self.kind(t) {
            TyKind::List(x) | TyKind::Iter(x) => x,
            _ => return self.unsupported(span, "a list of this type"),
        };
        let n = items.len() as i64;
        let esize = self.layout(elem).size as i64;
        let (buf, cap) = if n == 0 {
            let z = self.i64c(0);
            let np = self
                .emit(
                    Op::Cast(CastKind::IntToPtr, z, IrTy::Ptr),
                    Some(IrTy::Ptr),
                    span,
                )
                .unwrap_or(dst);
            (np, self.i64c(0))
        } else {
            let bytes = self.i64c((n * esize).max(1));
            let b = self
                .emit(Op::Alloc(bytes), Some(IrTy::Ptr), span)
                .unwrap_or(dst);
            (b, self.i64c(n))
        };
        // The list is complete (and owned) only at the end; elements that fail midway are not tracked.
        let whole = self.building(|s, held| {
            if n > 0 {
                s.hold_item(held, buf, None);
            }
            for (i, it) in items.iter().enumerate() {
                let p = s.addr(buf, (i as i64 * esize) as u32);
                if let Res::Never = s.into(it, p, elem) {
                    return false;
                }
                s.hold(held, p, elem);
            }
            true
        });
        if !whole {
            return Res::Never;
        }
        let len = self.i64c(n);
        self.store_at(dst, 0, buf);
        self.store_at(dst, 8, len);
        self.store_at(dst, 16, cap);
        Res::Unit
    }

    /// `[a, ...xs, b]`: an empty list that grows.
    fn list_with_spreads(
        &mut self,
        e: &'a Expr,
        items: &'a [ListItem],
        dst: Value,
        _t: Ty,
        elem: Ty,
    ) -> Res {
        let z = self.i64c(0);
        let np = self
            .emit(
                Op::Cast(CastKind::IntToPtr, z, IrTy::Ptr),
                Some(IrTy::Ptr),
                e.span,
            )
            .unwrap_or(dst);
        self.store_at(dst, 0, np);
        let z1 = self.i64c(0);
        self.store_at(dst, 8, z1);
        let z2 = self.i64c(0);
        self.store_at(dst, 16, z2);
        let mut held = Vec::new();
        self.hold(&mut held, dst, _t);
        let esize = self.layout(elem).size as i64;
        for it in items {
            if it.spread {
                let Res::Val(src) = self.expr(&it.value) else {
                    self.release(&held);
                    return Res::Never;
                };
                self.call_core_g("rtListSpread", &[elem], vec![dst, src]);
                continue;
            }
            // Push one element.
            let len = self.load_at(dst, 8, IrTy::I64);
            let one = self.i64c(1);
            let need = self
                .emit(Op::Bin(BinOp::Add, len, one), Some(IrTy::I64), e.span)
                .unwrap_or(len);
            let sz = self.i64c(esize);
            self.call_core("rtGrow", vec![dst, sz, need]);
            let data = self.load_at(dst, 0, IrTy::Ptr);
            let off = self
                .emit(Op::Bin(BinOp::Mul, len, sz), Some(IrTy::I64), e.span)
                .unwrap_or(len);
            let p = self
                .emit(Op::PtrAdd(data, off), Some(IrTy::Ptr), e.span)
                .unwrap_or(data);
            if let Res::Never = self.into(&it.value, p, elem) {
                self.release(&held);
                return Res::Never;
            }
            self.store_at(dst, 8, need);
        }
        self.release(&held);
        Res::Unit
    }

    pub(crate) fn repeat_lit(
        &mut self,
        e: &'a Expr,
        value: &'a Expr,
        count: &'a Expr,
        dst: Value,
        t: Ty,
    ) -> Res {
        if let TyKind::Array(elem, len) = self.kind(t) {
            // An array lives in place: the value is cloned into each slot.
            let tmp = self.slot_for(elem);
            if let Res::Never = self.into(value, tmp, elem) {
                return Res::Never;
            }
            let n = self.array_len(len);
            let nv = self.i64c(n);
            let esize = self.layout(elem).size;
            self.each_elem(dst, nv, esize, |s, p, _| s.clone_into(tmp, p, elem));
            self.drop_at(tmp, elem);
            return Res::Unit;
        }
        let elem = match self.kind(t) {
            TyKind::List(x) => x,
            _ => return self.unsupported(e.span, "a repeated list of this type"),
        };
        let Some(n) = self.scalar(count) else {
            return Res::Never;
        };
        let esize = self.layout(elem).size as i64;
        let sz = self.i64c(esize.max(1));
        // A negative count, or one whose bytes could never be allocated, stops the program.
        let zero = self.i64c(0);
        if let Some(neg) = self.emit(Op::Cmp(CmpOp::Lt, n, zero), Some(IrTy::Bool), e.span) {
            self.stop_if(neg, "negative list length");
        }
        let most = self.i64c((1i64 << 40) / esize.max(1));
        if let Some(big) = self.emit(Op::Cmp(CmpOp::Gt, n, most), Some(IrTy::Bool), e.span) {
            self.stop_if(big, "list length too large");
        }
        let bytes = self
            .emit(Op::Bin(BinOp::Mul, n, sz), Some(IrTy::I64), e.span)
            .unwrap_or(n);
        // No elements, no buffer: an empty list owns nothing, as with `[]`.
        let join = self.new_block(&[IrTy::Ptr]);
        let some = self.new_block(&[]);
        let nothing = self.new_block(&[]);
        if let Some(c) = self.emit(Op::Cmp(CmpOp::Eq, n, zero), Some(IrTy::Bool), e.span) {
            self.branch(c, nothing, some);
        }
        self.start(some);
        let fresh = self
            .emit(Op::Alloc(bytes), Some(IrTy::Ptr), e.span)
            .unwrap_or(dst);
        self.jump(join, vec![fresh]);
        self.start(nothing);
        let np = self
            .emit(
                Op::Cast(CastKind::IntToPtr, zero, IrTy::Ptr),
                Some(IrTy::Ptr),
                e.span,
            )
            .unwrap_or(dst);
        self.jump(join, vec![np]);
        self.start(join);
        let buf = self.f.func.block_params(join)[0];
        // The value is built once and cloned into each place.
        let tmp = self.slot_for(elem);
        if let Res::Never = self.into(value, tmp, elem) {
            return Res::Never;
        }
        let head = self.new_block(&[IrTy::I64]);
        let body = self.new_block(&[]);
        let done = self.new_block(&[]);
        let zero = self.i64c(0);
        self.jump(head, vec![zero]);
        self.start(head);
        let i = self.f.func.block_params(head)[0];
        if let Some(c) = self.emit(Op::Cmp(CmpOp::Lt, i, n), Some(IrTy::Bool), e.span) {
            self.branch(c, body, done);
        }
        self.start(body);
        let off = self
            .emit(Op::Bin(BinOp::Mul, i, sz), Some(IrTy::I64), e.span)
            .unwrap_or(i);
        let p = self
            .emit(Op::PtrAdd(buf, off), Some(IrTy::Ptr), e.span)
            .unwrap_or(buf);
        self.clone_into(tmp, p, elem);
        let one = self.i64c(1);
        let next = self
            .emit(Op::Bin(BinOp::Add, i, one), Some(IrTy::I64), e.span)
            .unwrap_or(i);
        self.jump(head, vec![next]);
        self.start(done);
        // The template itself is dropped.
        self.drop_at(tmp, elem);
        self.store_at(dst, 0, buf);
        self.store_at(dst, 8, n);
        self.store_at(dst, 16, n);
        Res::Unit
    }

    /// `xs[a..b]` and `s[a..b]`: a view of part of a list or of text.
    pub(crate) fn slice_expr(&mut self, e: &'a Expr, dst: Value, t: Ty) -> Res {
        let ExprKind::Index { base, index } = &e.kind else {
            return self.unsupported(e.span, "this slice");
        };
        let ExprKind::Range {
            start,
            end,
            inclusive,
            ..
        } = &index.kind
        else {
            return self.unsupported(e.span, "this slice");
        };
        let Some(bt) = self.ty_of(base) else {
            return self.unsupported(e.span, "slicing a value of unknown type");
        };
        let esize = match self.kind(bt) {
            TyKind::String | TyKind::Str => 1,
            TyKind::List(x) | TyKind::Iter(x) => self.layout(x).size as i64,
            TyKind::Array(x, _) => self.layout(x).size as i64,
            _ => return self.unsupported(e.span, "slicing this type"),
        };
        let Res::Val(h) = self.expr(base) else {
            return Res::Never;
        };
        // An array is its elements in place: its address is the data and its length is in the type.
        let array_len = match self.kind(bt) {
            TyKind::Array(_, n) => Some(self.array_len(n)),
            _ => None,
        };
        let len = match array_len {
            Some(n) => self.i64c(n),
            None => self.load_at(h, 8, IrTy::I64),
        };
        let lo = match start {
            Some(s) => match self.scalar(s) {
                Some(v) => v,
                None => return Res::Never,
            },
            None => self.i64c(0),
        };
        let hi = match end {
            Some(x) => match self.scalar(x) {
                Some(v) => {
                    if *inclusive {
                        let one = self.i64c(1);
                        self.emit(Op::Bin(BinOp::Add, v, one), Some(IrTy::I64), e.span)
                            .unwrap_or(v)
                    } else {
                        v
                    }
                }
                None => return Res::Never,
            },
            None => len,
        };
        // 0 <= lo <= hi <= len, compared as unsigned numbers.
        if let Some(bad) = self.emit(Op::Cmp(CmpOp::UGt, hi, len), Some(IrTy::Bool), e.span) {
            self.stop_if(bad, "slice out of range");
        }
        if let Some(bad) = self.emit(Op::Cmp(CmpOp::UGt, lo, hi), Some(IrTy::Bool), e.span) {
            self.stop_if(bad, "slice out of range");
        }
        let data = match array_len {
            Some(_) => h,
            None => self.load_at(h, 0, IrTy::Ptr),
        };
        // Text is UTF-8, and a slice of it must be too: neither end may fall inside a character.
        // The start and the end of the text are never inside a character, so those cuts need no check.
        if matches!(self.kind(bt), TyKind::String | TyKind::Str) {
            let zero = |x: &Expr| matches!(x.kind, ExprKind::Int) && self.src_text(x.span) == "0";
            let checks_start = start.as_deref().is_some_and(|x| !zero(x));
            if checks_start {
                self.cut_check(data, len, lo, e.span);
            }
            if end.is_some() {
                self.cut_check(data, len, hi, e.span);
            }
        }
        let sz = self.i64c(esize);
        let off = self
            .emit(Op::Bin(BinOp::Mul, lo, sz), Some(IrTy::I64), e.span)
            .unwrap_or(lo);
        let p = self
            .emit(Op::PtrAdd(data, off), Some(IrTy::Ptr), e.span)
            .unwrap_or(data);
        let n = self
            .emit(Op::Bin(BinOp::Sub, hi, lo), Some(IrTy::I64), e.span)
            .unwrap_or(hi);
        self.store_at(dst, 0, p);
        self.store_at(dst, 8, n);
        // A list slice is a list that owns nothing; text slices are `str`.
        if self.fields_len(t) == 3 {
            let z = self.i64c(0);
            self.store_at(dst, 16, z);
        }
        Res::Unit
    }

    /// Stops when the byte at `at` of the text continues a character (10xxxxxx), so a slice would cut it.
    /// Written out here and not as a library call: two tests per cut, with the stop out of the way.
    fn cut_check(&mut self, data: Value, len: Value, at: Value, span: Span) {
        let Some(inside) = self.emit(Op::Cmp(CmpOp::ULt, at, len), Some(IrTy::Bool), span) else {
            return;
        };
        let look = self.new_block(&[]);
        let done = self.new_block(&[]);
        self.branch(inside, look, done);
        self.start(look);
        let p = self
            .emit(Op::PtrAdd(data, at), Some(IrTy::Ptr), span)
            .unwrap_or(data);
        let byte = self.load_at(p, 0, IrTy::I8);
        let wide = self
            .emit(
                Op::Cast(CastKind::ZExt, byte, IrTy::I64),
                Some(IrTy::I64),
                span,
            )
            .unwrap_or(byte);
        let mask = self.i64c(192);
        let top = self
            .emit(Op::Bin(BinOp::And, wide, mask), Some(IrTy::I64), span)
            .unwrap_or(wide);
        let continuation = self.i64c(128);
        if let Some(bad) = self.emit(
            Op::Cmp(CmpOp::Eq, top, continuation),
            Some(IrTy::Bool),
            span,
        ) {
            self.stop_if(bad, "slice splits a character");
        }
        self.jump(done, Vec::new());
        self.start(done);
    }

    /// `for i of r` where `r` is a range kept in a variable (or any range value): read its ends and flags.
    fn for_range_var(
        &mut self,
        label: Option<String>,
        pat: &'a Pattern,
        iter: &'a Expr,
        elem: Ty,
        ty: IrTy,
        body: &mut LoopBody<'a, '_>,
    ) -> Res {
        let var = match &pat.kind {
            PatternKind::Binding { name, mode: None } => {
                self.res.decls.get(&(self.f.file, name.span.start)).copied()
            }
            PatternKind::Wildcard => None,
            _ => return self.unsupported(pat.span, "this `for` pattern"),
        };
        let Some(rt) = self.ty_of(iter) else {
            return self.unsupported(iter.span, "looping over a value of unknown type");
        };
        let fs = self.struct_fields(rt);
        if fs.len() != 6 {
            return self.unsupported(iter.span, "a range of this type");
        }
        self.push_scope();
        let Res::Val(h) = self.expr(iter) else {
            self.f.scopes.pop();
            return Res::Never;
        };
        let a = self.load_at(h, fs[0].off, ty);
        let b = self.load_at(h, fs[1].off, ty);
        let inclusive = self.load_at(h, fs[2].off, IrTy::Bool);
        let signed = self.is_signed(elem);
        // The step of a range written with `step`; a step of zero would never end.
        let step = if ty.is_int() {
            let s = self.load_at(h, fs[5].off, IrTy::I64);
            let zero = self.i64c(0);
            if let Some(z) = self.emit(Op::Cmp(CmpOp::Eq, s, zero), Some(IrTy::Bool), iter.span) {
                self.stop_if(z, "range step is zero");
            }
            Some(self.resize(s, ty, true, iter.span))
        } else {
            None
        };
        let r = self.for_range_vals(
            label,
            var,
            ty,
            signed,
            a,
            b,
            super::expr::Incl::Dynamic(inclusive),
            step,
            body,
            iter.span,
        );
        if !matches!(r, Res::Never) {
            self.pop_scope();
        } else {
            self.f.scopes.pop();
        }
        r
    }

    /// `for i of r` where `r` is a range of wide integers or soft floats kept in a variable.
    fn for_range_var_mem(
        &mut self,
        label: Option<String>,
        pat: &'a Pattern,
        iter: &'a Expr,
        elem: Ty,
        m: super::memnum::MemNum,
        body: &mut LoopBody<'a, '_>,
    ) -> Res {
        let var = match &pat.kind {
            PatternKind::Binding { name, mode: None } => {
                self.res.decls.get(&(self.f.file, name.span.start)).copied()
            }
            PatternKind::Wildcard => None,
            _ => return self.unsupported(pat.span, "this `for` pattern"),
        };
        let Some(rt) = self.ty_of(iter) else {
            return self.unsupported(iter.span, "looping over a value of unknown type");
        };
        let fs = self.struct_fields(rt);
        if fs.len() != 6 {
            return self.unsupported(iter.span, "a range of this type");
        }
        self.push_scope();
        let Res::Val(h) = self.expr(iter) else {
            self.f.scopes.pop();
            return Res::Never;
        };
        let start = self.addr(h, fs[0].off);
        let end = self.addr(h, fs[1].off);
        let inclusive = self.load_at(h, fs[2].off, IrTy::Bool);
        let cur = self.mem_slot(m);
        self.copy_bytes(cur, start, self.mem_bytes(m));
        // The step is kept as an `i64`; a wide range widens it again.
        let step = match m {
            super::memnum::MemNum::Wide(n, signed) => {
                let sv = self.load_at(h, fs[5].off, IrTy::I64);
                let zero = self.i64c(0);
                if let Some(z) =
                    self.emit(Op::Cmp(CmpOp::Eq, sv, zero), Some(IrTy::Bool), iter.span)
                {
                    self.stop_if(z, "range step is zero");
                }
                Some(self.wide_from_i64(sv, n, signed))
            }
            _ => None,
        };
        let r = self.for_range_mem_vals(
            label,
            var,
            elem,
            m,
            cur,
            end,
            super::expr::Incl::Dynamic(inclusive),
            step,
            body,
            iter.span,
        );
        if !matches!(r, Res::Never) {
            self.pop_scope();
        } else {
            self.f.scopes.pop();
        }
        r
    }

    fn fields_len(&mut self, t: Ty) -> usize {
        self.struct_fields(t).len()
    }

    // ---- Loops over lists --------------------------------------------------------------------------------------------------------------

    pub(crate) fn for_each(
        &mut self,
        label: Option<String>,
        pats: &'a [Pattern],
        iter: &'a Expr,
        body: &mut LoopBody<'a, '_>,
        keys_only: bool,
    ) -> Res {
        if !keys_only {
            if let Some(r) = self.for_generator(label.clone(), pats, iter, body) {
                return r;
            }
        }
        let (iter, adapters) = match (pats, keys_only) {
            ([_], false) => self.peel_adapters(iter),
            _ => (iter, Vec::new()),
        };
        // An iterator ending that may read the list in place says which `.iter()` to leave out.
        let iter = match (self.f.in_place_source.take(), &iter.kind) {
            (Some(at), ExprKind::Call { callee, .. }) => match &callee.kind {
                ExprKind::Field { base, .. } if (base.span.start, base.span.end) == at => base,
                _ => iter,
            },
            _ => iter,
        };
        if let ([p], false) = (pats, keys_only) {
            if let Some(src) = self.fused_source(iter) {
                return self.for_fused(label, p, src, adapters, iter.span, body);
            }
        }
        let Some(it) = self.ty_of(iter) else {
            return self.unsupported(iter.span, "looping over a value of unknown type");
        };
        if let (TyKind::Range(x), [pat], false) = (self.kind(it), pats, keys_only) {
            if let Some(ty) = self.scalar_of(x) {
                return self.for_range_var(label, pat, iter, x, ty, body);
            }
            if let Some(m) = self.mem_num(x) {
                return self.for_range_var_mem(label, pat, iter, x, m, body);
            }
        }
        let mut val_ty = None;
        let mut array_len = None;
        let mut soa_elem = None;
        let mut strand = false;
        let elem = match self.kind(it) {
            // A strand view (`core.braid`): the elements are `stride` bytes apart, starting at `addr`.
            TyKind::Adt(d, args)
                if args.len() == 1
                    && matches!(self.res.def(d).name.as_str(), "strand" | "strand_mut") =>
            {
                strand = true;
                args[0]
            }
            TyKind::Soa(x, _) => {
                soa_elem = Some(x);
                x
            }
            TyKind::List(x) | TyKind::Iter(x) | TyKind::Set(x) => x,
            TyKind::Array(x, len) => {
                array_len = Some(self.array_len(len));
                x
            }
            TyKind::Map(k, v) => {
                val_ty = Some(v);
                k
            }
            _ => return self.unsupported(iter.span, "looping over this"),
        };
        self.push_scope();
        let braid = self.braid_walk(iter, elem);
        let source = braid.map_or(iter, |b| b.base);
        let Res::Val(mut h) = self.expr(source) else {
            self.f.scopes.pop();
            return Res::Never;
        };
        let esize = self.layout(elem).size as i64;
        let mut stride = None;
        if let Some(b) = braid {
            // The loop sees the braid as it was when it started, whatever the body does to the original.
            let slot = self.slot_for(b.ty);
            self.clone_into(h, slot, b.ty);
            h = self.at(slot, b.offset);
            stride = Some(self.i64c(b.stride));
        }
        let (len, data) = match array_len {
            _ if braid.is_some() => (self.i64c(braid.map_or(0, |b| b.count)), h),
            Some(n) => (self.i64c(n), h),
            None if strand => {
                let fs = self.struct_fields(it);
                stride = Some(self.load_at(h, fs[1].off, IrTy::I64));
                (
                    self.load_at(h, fs[2].off, IrTy::I64),
                    self.load_at(h, fs[0].off, IrTy::Ptr),
                )
            }
            None => (self.load_at(h, 8, IrTy::I64), self.load_at(h, 0, IrTy::Ptr)),
        };
        let fns = self.eval_adapters(&adapters, iter.span);
        let head = self.new_block(&[IrTy::I64]);
        let body_b = self.new_block(&[]);
        let step = self.new_block(&[]);
        let exit = self.new_block(&[]);
        let zero = self.i64c(0);
        self.jump(head, vec![zero]);
        self.start(head);
        let i = self.f.func.block_params(head)[0];
        if let Some(c) = self.emit(Op::Cmp(CmpOp::Lt, i, len), Some(IrTy::Bool), iter.span) {
            self.branch(c, body_b, exit);
        }
        self.start(body_b);
        let sz = stride.unwrap_or_else(|| self.i64c(esize));
        let off = self
            .emit(Op::Bin(BinOp::Mul, i, sz), Some(IrTy::I64), iter.span)
            .unwrap_or(i);
        let mut ep = self
            .emit(Op::PtrAdd(data, off), Some(IrTy::Ptr), iter.span)
            .unwrap_or(data);
        // A `soa` element is gathered from the columns for the length of one turn.
        let soa_tmp = soa_elem.map(|x| self.slot_for(x));
        if let (Some(x), Some(tmp)) = (soa_elem, soa_tmp) {
            self.soa_gather(h, i, tmp, x);
            ep = tmp;
        }
        let int = self.types.int;
        let bind_fail = self.stop_block("pattern did not match");
        let depth = self.f.scopes.len();
        // A map's values live after its keys, in the same block.
        let vp = match val_ty {
            Some(vt) if !keys_only => {
                let ksz = self.i64c(esize);
                let cap = self.load_at(h, 16, IrTy::I64);
                let span_ = iter.span;
                let raw = self
                    .emit(Op::Bin(BinOp::Mul, cap, ksz), Some(IrTy::I64), span_)
                    .unwrap_or(cap);
                let seven = self.i64c(7);
                let up = self
                    .emit(Op::Bin(BinOp::Add, raw, seven), Some(IrTy::I64), span_)
                    .unwrap_or(raw);
                let mask = self.i64c(-8);
                let base_off = self
                    .emit(Op::Bin(BinOp::And, up, mask), Some(IrTy::I64), span_)
                    .unwrap_or(up);
                let vsize = self.layout(vt).size as i64;
                let vsz = self.i64c(vsize);
                let voff = self
                    .emit(Op::Bin(BinOp::Mul, i, vsz), Some(IrTy::I64), span_)
                    .unwrap_or(i);
                let tot = self
                    .emit(Op::Bin(BinOp::Add, base_off, voff), Some(IrTy::I64), span_)
                    .unwrap_or(voff);
                let p = self
                    .emit(Op::PtrAdd(data, tot), Some(IrTy::Ptr), span_)
                    .unwrap_or(data);
                Some((p, vt))
            }
            _ => None,
        };
        match (pats, vp) {
            ([p], None) => {
                let Some((ep, elem)) = self.apply_adapters(&fns, ep, elem, step, iter.span) else {
                    return Res::Never;
                };
                self.f.item = Some(LoopItem::At(ep, elem));
                if !self.pat_test(p, ep, elem, bind_fail) {
                    return Res::Never;
                }
            }
            ([p], Some((vp, vt))) => {
                // The pair `(key, value)` as one tuple value that owns nothing.
                let tt = self.types.tuple(vec![elem, vt]);
                let slot = self.slot_for(tt);
                let fs = self.struct_fields(tt);
                let (k0, v0) = (self.at(slot, fs[0].off), self.at(slot, fs[1].off));
                self.copy_mem(k0, ep, elem);
                self.copy_mem(v0, vp, vt);
                if !self.pat_test(p, slot, tt, bind_fail) {
                    return Res::Never;
                }
            }
            ([pk, pv], Some((vp, vt))) => {
                if !self.pat_test(pk, ep, elem, bind_fail) || !self.pat_test(pv, vp, vt, bind_fail)
                {
                    return Res::Never;
                }
            }
            ([pi, pe], None) => {
                // `for i, x of xs`: the position, then the element.
                let slot = self.slot_for(int);
                self.store_scalar_ty(slot, i);
                if !self.pat_test(pi, slot, int, bind_fail)
                    || !self.pat_test(pe, ep, elem, bind_fail)
                {
                    return Res::Never;
                }
            }
            _ => return self.unsupported(iter.span, "this `for` pattern"),
        }
        self.f.loops.push(LoopCtx {
            label,
            cont: step,
            exit,
            break_ty: None,
            break_dst: None,
            scope_depth: depth,
            break_depth: None,
        });
        let void = self.types.void;
        let r = self.run_body(body, void);
        if !matches!(r, Res::Never) {
            self.jump(step, vec![]);
        }
        self.f.loops.pop();
        self.start(step);
        // `for inout p of points`: what the turn changed goes back into the columns.
        if let (Some(x), Some(tmp)) = (soa_elem, soa_tmp) {
            if pats.iter().any(|p| {
                matches!(
                    p.kind,
                    PatternKind::Binding {
                        mode: Some(Mode::Inout),
                        ..
                    }
                )
            }) {
                self.soa_scatter(h, i, tmp, x);
            }
        }
        let one = self.i64c(1);
        if let Some(next) = self.emit(Op::Bin(BinOp::Add, i, one), Some(IrTy::I64), iter.span) {
            self.jump(head, vec![next]);
        }
        self.start(exit);
        self.pop_scope();
        Res::Unit
    }
}

/// Where `braid_walk` found the slots of a braid loop.
#[derive(Clone, Copy)]
struct BraidWalk<'a> {
    base: &'a Expr,
    ty: Ty,
    offset: u32,
    stride: i64,
    count: i64,
}

/// A producer a `for` loop pulls from in place, without building a list.
#[derive(Clone, Copy)]
pub(crate) enum Fused<'a> {
    /// `s.chars()`
    Chars(&'a Expr),
    /// `s.bytes()`
    Bytes(&'a Expr),
    /// `s.split(sep)`
    Split(&'a Expr, &'a Expr),
}

impl<'a> Lowerer<'a> {
    /// `x.pairIter()`, `x.evens()` or `x.odds()` on a braid of two plain types: the loop can read the slots where they
    /// lie in one copy of the braid, instead of building a list of them first.
    fn braid_walk(&mut self, e: &'a Expr, elem: Ty) -> Option<BraidWalk<'a>> {
        let ExprKind::Call { callee, args, .. } = &strip_parens(e).kind else {
            return None;
        };
        let ExprKind::Field {
            base,
            name,
            optional: false,
        } = &strip_parens(callee).kind
        else {
            return None;
        };
        let ty = self.ty_of(base)?;
        let TyKind::AltTuple(cycle, _) = self.kind(ty) else {
            return None;
        };
        if !args.is_empty() || cycle.len() != 2 || self.needs_drop(elem) {
            return None;
        }
        let fs = self.struct_fields(ty);
        if fs.len() < 3 || fs.iter().any(|f| self.needs_drop(f.ty)) {
            return None;
        }
        let n = fs.len() as i64;
        let (offset, count) = match self.src_text(name.span) {
            "pairIter" => (0, n / 2),
            "evens" => (0, (n + 1) / 2),
            "odds" => (fs[1].off, n / 2),
            _ => return None,
        };
        Some(BraidWalk {
            base,
            ty,
            offset,
            stride: (fs[2].off - fs[0].off) as i64,
            count,
        })
    }

    /// `s.chars()`, `s.bytes()` or `s.split(sep)` on a `str` or `string`.
    pub(crate) fn fused_source(&mut self, e: &'a Expr) -> Option<Fused<'a>> {
        let ExprKind::Call { callee, args, .. } = &e.kind else {
            return None;
        };
        let ExprKind::Field {
            base,
            name,
            optional: false,
        } = &strip_parens(callee).kind
        else {
            return None;
        };
        let bt = self.ty_of(base)?;
        if !matches!(self.kind(bt), TyKind::Str | TyKind::String) {
            return None;
        }
        let plain = args
            .iter()
            .all(|a| a.mode.is_none() && a.label.is_none() && !a.spread);
        match (self.src_text(name.span), args.len()) {
            ("chars", 0) => Some(Fused::Chars(base)),
            ("bytes", 0) => Some(Fused::Bytes(base)),
            ("split", 1) if plain => {
                let st = self.ty_of(&args[0].value)?;
                matches!(self.kind(st), TyKind::Str | TyKind::String)
                    .then_some(Fused::Split(base, &args[0].value))
            }
            _ => None,
        }
    }

    /// `for x of <source> { body }`: one element per turn, taken from the text itself, so no list is built.
    /// `chars` keeps the width of the character in a slot for the step; `split` keeps the next search position.
    fn for_fused(
        &mut self,
        label: Option<String>,
        pat: &'a Pattern,
        src: Fused<'a>,
        adapters: Vec<Adapter<'a>>,
        span: Span,
        body: &mut LoopBody<'a, '_>,
    ) -> Res {
        let (base, sep) = match src {
            Fused::Chars(b) | Fused::Bytes(b) => (b, None),
            Fused::Split(b, s) => (b, Some(s)),
        };
        self.push_scope();
        let Res::Val(h) = self.expr(base) else {
            self.f.scopes.pop();
            return Res::Never;
        };
        let sh = match sep {
            Some(s) => {
                let Res::Val(sh) = self.expr(s) else {
                    self.f.scopes.pop();
                    return Res::Never;
                };
                Some(sh)
            }
            None => None,
        };
        let len = self.load_at(h, 8, IrTy::I64);
        let data = self.load_at(h, 0, IrTy::Ptr);
        let int = self.types.int;
        let (elem_ty, one_more) = match src {
            Fused::Chars(_) => (self.types.char_, false),
            Fused::Bytes(_) => (self.types.mk(TyKind::Int(crate::types::IntKind::U8)), false),
            Fused::Split(..) => (self.types.str_, true),
        };
        let nslot = self.slot_for(int);
        let eslot = self.slot_for(elem_ty);
        // `split` runs while the position is at most the length (the position after the last piece is length + 1).
        let limit = if one_more {
            let one = self.i64c(1);
            self.emit(Op::Bin(BinOp::Add, len, one), Some(IrTy::I64), span)
                .unwrap_or(len)
        } else {
            len
        };
        let fns = self.eval_adapters(&adapters, span);
        let head = self.new_block(&[IrTy::I64]);
        let body_b = self.new_block(&[]);
        let step = self.new_block(&[]);
        let exit = self.new_block(&[]);
        let zero = self.i64c(0);
        self.jump(head, vec![zero]);
        self.start(head);
        let i = self.f.func.block_params(head)[0];
        if let Some(c) = self.emit(Op::Cmp(CmpOp::Lt, i, limit), Some(IrTy::Bool), span) {
            self.branch(c, body_b, exit);
        }
        self.start(body_b);
        match src {
            Fused::Chars(_) => {
                // ASCII is the common case: one load, one compare, no decoding. Anything else calls `rtCharAtSlow`.
                let p = self
                    .emit(Op::PtrAdd(data, i), Some(IrTy::Ptr), span)
                    .unwrap_or(data);
                let Some(b) = self.emit(Op::Load(IrTy::Int(8), p), Some(IrTy::Int(8)), span) else {
                    self.f.scopes.pop();
                    return Res::Never;
                };
                let b64 = self
                    .emit(
                        Op::Cast(CastKind::ZExt, b, IrTy::I64),
                        Some(IrTy::I64),
                        span,
                    )
                    .unwrap_or(b);
                let limit128 = self.i64c(128);
                let ascii_b = self.new_block(&[]);
                let wide_b = self.new_block(&[]);
                let join_b = self.new_block(&[]);
                if let Some(c) =
                    self.emit(Op::Cmp(CmpOp::Lt, b64, limit128), Some(IrTy::Bool), span)
                {
                    self.branch(c, ascii_b, wide_b);
                }
                self.start(ascii_b);
                let one = self.i64c(1);
                let next = self
                    .emit(Op::Bin(BinOp::Add, i, one), Some(IrTy::I64), span)
                    .unwrap_or(i);
                self.store_scalar_ty(nslot, next);
                let ch = self
                    .emit(
                        Op::Cast(CastKind::Trunc, b64, IrTy::Int(32)),
                        Some(IrTy::Int(32)),
                        span,
                    )
                    .unwrap_or(b64);
                self.store_scalar_ty(eslot, ch);
                self.jump(join_b, vec![]);
                self.start(wide_b);
                let Some(r) = self.call_core("rtCharAtSlow", vec![data, i, len]) else {
                    self.f.scopes.pop();
                    return Res::Never;
                };
                let three = self.i64c(3);
                let seven = self.i64c(7);
                let code = self
                    .emit(Op::Bin(BinOp::Shr, r, three), Some(IrTy::I64), span)
                    .unwrap_or(r);
                let width = self
                    .emit(Op::Bin(BinOp::And, r, seven), Some(IrTy::I64), span)
                    .unwrap_or(r);
                let next = self
                    .emit(Op::Bin(BinOp::Add, i, width), Some(IrTy::I64), span)
                    .unwrap_or(i);
                self.store_scalar_ty(nslot, next);
                let ch = self
                    .emit(
                        Op::Cast(CastKind::Trunc, code, IrTy::Int(32)),
                        Some(IrTy::Int(32)),
                        span,
                    )
                    .unwrap_or(code);
                self.store_scalar_ty(eslot, ch);
                self.jump(join_b, vec![]);
                self.start(join_b);
            }
            Fused::Bytes(_) => {
                let p = self
                    .emit(Op::PtrAdd(data, i), Some(IrTy::Ptr), span)
                    .unwrap_or(data);
                let b = self.emit(Op::Load(IrTy::Int(8), p), Some(IrTy::Int(8)), span);
                if let Some(b) = b {
                    self.store_scalar_ty(eslot, b);
                }
                let one = self.i64c(1);
                let next = self
                    .emit(Op::Bin(BinOp::Add, i, one), Some(IrTy::I64), span)
                    .unwrap_or(i);
                self.store_scalar_ty(nslot, next);
            }
            Fused::Split(..) => {
                let sh = sh.unwrap_or(h);
                let sn = self.load_at(sh, 8, IrTy::I64);
                let sp = self.load_at(sh, 0, IrTy::Ptr);
                let Some(end) = self.call_core("rtSplitEnd", vec![data, len, sp, sn, i]) else {
                    self.f.scopes.pop();
                    return Res::Never;
                };
                let Some(next) = self.call_core("rtSplitAfter", vec![end, len, sn]) else {
                    self.f.scopes.pop();
                    return Res::Never;
                };
                self.store_scalar_ty(nslot, next);
                let piece = self
                    .emit(Op::PtrAdd(data, i), Some(IrTy::Ptr), span)
                    .unwrap_or(data);
                let plen = self
                    .emit(Op::Bin(BinOp::Sub, end, i), Some(IrTy::I64), span)
                    .unwrap_or(end);
                self.store_at(eslot, 0, piece);
                self.store_at(eslot, 8, plen);
            }
        }
        let bind_fail = self.stop_block("pattern did not match");
        let depth = self.f.scopes.len();
        let Some((eslot, elem_ty)) = self.apply_adapters(&fns, eslot, elem_ty, step, span) else {
            return Res::Never;
        };
        self.f.item = Some(LoopItem::At(eslot, elem_ty));
        if !self.pat_test(pat, eslot, elem_ty, bind_fail) {
            return Res::Never;
        }
        self.f.loops.push(LoopCtx {
            label,
            cont: step,
            exit,
            break_ty: None,
            break_dst: None,
            scope_depth: depth,
            break_depth: None,
        });
        let void = self.types.void;
        let r = self.run_body(body, void);
        if !matches!(r, Res::Never) {
            self.jump(step, vec![]);
        }
        self.f.loops.pop();
        self.start(step);
        let next = self.load_at(nslot, 0, IrTy::I64);
        self.jump(head, vec![next]);
        self.start(exit);
        self.pop_scope();
        Res::Unit
    }
}

/// A `map` or `filter` step of a chain a `for` loop runs element by element.
#[derive(Clone, Copy)]
pub(crate) enum Adapter<'a> {
    Map(&'a Expr),
    Filter(&'a Expr),
}

/// An adapter whose function value has been made once, before the loop.
pub(crate) struct AdapterFn {
    map: bool,
    pub ft: Ty,
    pub fv: Value,
}

impl<'a> Lowerer<'a> {
    /// `src.map(f).filter(p)...` over an iterator of plain values (no drop glue, so no element needs an owner):
    /// the source and the steps in the order they apply. Anything else is the source itself.
    pub(crate) fn peel_adapters(&mut self, e: &'a Expr) -> (&'a Expr, Vec<Adapter<'a>>) {
        let mut steps = Vec::new();
        let mut cur = e;
        while let ExprKind::Call { callee, args, .. } = &strip_parens(cur).kind {
            let ExprKind::Field {
                base,
                name,
                optional: false,
            } = &strip_parens(callee).kind
            else {
                break;
            };
            let [a] = args.as_slice() else {
                break;
            };
            if a.mode.is_some() || a.label.is_some() || a.spread {
                break;
            }
            let map = match self.src_text(name.span) {
                "map" => true,
                "filter" => false,
                _ => break,
            };
            let f = &a.value;
            if !matches!(
                strip_parens(f).kind,
                ExprKind::Closure(_) | ExprKind::Name(_)
            ) {
                break;
            }
            let (Some(bt), Some(rt)) = (self.ty_of(base), self.ty_of(cur)) else {
                break;
            };
            let (TyKind::Iter(from), TyKind::Iter(to)) = (self.kind(bt), self.kind(rt)) else {
                break;
            };
            if self.needs_drop(from) || self.needs_drop(to) {
                break;
            }
            steps.push(if map {
                Adapter::Map(f)
            } else {
                Adapter::Filter(f)
            });
            cur = base;
        }
        steps.reverse();
        (cur, steps)
    }

    /// Makes the function value of each step once, before the loop (so a closure is built once, as in the eager chain).
    pub(crate) fn eval_adapters(&mut self, steps: &[Adapter<'a>], span: Span) -> Vec<AdapterFn> {
        let mut out = Vec::new();
        for s in steps {
            let (map, f) = match s {
                Adapter::Map(f) => (true, *f),
                Adapter::Filter(f) => (false, *f),
            };
            let Some(ft) = self.ty_of(f) else {
                self.unsupported(span, "a function of unknown type");
                break;
            };
            if let ExprKind::Closure(_) = &strip_parens(f).kind {
                let sp = strip_parens(f).span;
                self.f.stack_env = Some((sp.start, sp.end));
            }
            let Res::Val(fv) = self.expr(f) else {
                break;
            };
            // The value must outlive the loop's turns: copy the two words into a slot.
            let slot = self.slot_for(ft);
            let code = self.load_at(fv, 0, IrTy::Ptr);
            let env = self.load_at(fv, 8, IrTy::Ptr);
            self.store_at(slot, 0, code);
            self.store_at(slot, 8, env);
            out.push(AdapterFn { map, ft, fv: slot });
        }
        out
    }

    /// Runs the steps on the element at `ep` (type `elem`): a `filter` that says no goes to `step`; a `map`
    /// replaces the element with its result. Returns where the final element is and its type.
    pub(crate) fn apply_adapters(
        &mut self,
        fns: &[AdapterFn],
        mut ep: Value,
        mut elem: Ty,
        step: BlockId,
        span: Span,
    ) -> Option<(Value, Ty)> {
        for f in fns {
            let Some(sig) = self.fn_value_sig(f.ft) else {
                self.unsupported(span, "calling something that is not a function");
                return None;
            };
            if f.map {
                let slot = self.slot_for(sig.ret);
                let r = self.call_fn_at(span, f.ft, f.fv, vec![ArgSource::Addr(ep)], Some(slot));
                match r {
                    Res::Val(v) => self.store_scalar_ty(slot, v),
                    Res::Never => return None,
                    _ => {}
                }
                ep = slot;
                elem = sig.ret;
            } else {
                let Res::Val(keep) =
                    self.call_fn_at(span, f.ft, f.fv, vec![ArgSource::Addr(ep)], None)
                else {
                    return None;
                };
                let next = self.new_block(&[]);
                self.branch(keep, next, step);
                self.start(next);
            }
        }
        Some((ep, elem))
    }
}
