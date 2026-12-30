//! What a value points into.
//!
//! Pelago passes values by `let`, `inout` and `sink`; the only values that point at memory they do not own
//! are views (`str`, a window, a strand), iterators, and closures. This module answers one question about an
//! expression that is about to be kept somewhere of a given type: which variables does the result point into,
//! and does it point into a temporary that dies with the statement? The answer follows the value through
//! literals, constructors, branches, calls and names that already hold views. Where a call is concerned, the
//! result may point into any argument it was lent, so all of them count.

use super::*;

/// What a kept value points into.
#[derive(Default)]
pub(super) struct Sources {
    pub places: Vec<PlaceKey>,
    /// The span of a temporary the value points into.
    pub temp: Option<Span>,
}

impl Sources {
    fn add(&mut self, p: PlaceKey) {
        if !self
            .places
            .iter()
            .any(|q| q.root == p.root && q.segs == p.segs)
        {
            self.places.push(p);
        }
    }
}

impl<'a> Walker<'a> {
    fn ty_of(&self, e: &Expr) -> Option<Ty> {
        self.typed
            .tys
            .get(&(self.file, e.span.start, e.span.end))
            .copied()
    }

    /// Is this a `strand_mut`, or a value with one inside?
    pub(super) fn holds_strand_mut(&self, t: Ty) -> bool {
        self.holds_strand_mut_within(t, 0)
    }

    fn holds_strand_mut_within(&self, t: Ty, depth: u32) -> bool {
        if depth > 5 {
            return false;
        }
        let inner = |t: Ty| self.holds_strand_mut_within(t, depth + 1);
        match self.typed.types.kind_of(t) {
            TyKind::List(x) | TyKind::Array(x, _) | TyKind::Option(x) | TyKind::Box(x) => inner(*x),
            TyKind::Map(a, b) | TyKind::Result(a, b) => inner(*a) || inner(*b),
            TyKind::Tuple(ts) => ts.iter().any(|x| inner(*x)),
            TyKind::Adt(d, args) => {
                self.res.def(*d).name == "strand_mut" || args.iter().any(|x| inner(*x))
            }
            _ => false,
        }
    }

    /// Can a value of this type point into memory that something else owns?
    pub(super) fn holds_view(&self, t: Ty) -> bool {
        self.holds_view_within(t, 0)
    }

    fn holds_view_within(&self, t: Ty, depth: u32) -> bool {
        if depth > 5 {
            return false;
        }
        let inner = |t: Ty| self.holds_view_within(t, depth + 1);
        match self.typed.types.kind_of(t) {
            TyKind::Str | TyKind::Slice(_) | TyKind::Iter(_) => true,
            TyKind::List(x)
            | TyKind::Array(x, _)
            | TyKind::Set(x)
            | TyKind::Option(x)
            | TyKind::Box(x) => inner(*x),
            TyKind::Map(a, b) | TyKind::Result(a, b) => inner(*a) || inner(*b),
            TyKind::Tuple(ts) => ts.iter().any(|x| inner(*x)),
            TyKind::Adt(d, args) => {
                matches!(self.res.def(*d).name.as_str(), "strand" | "strand_mut")
                    || args.iter().any(|x| inner(*x))
                    || self.typed.adts.get(d).is_some_and(|a| {
                        a.fields.iter().any(|f| inner(f.1))
                            || a.variants.iter().any(|v| v.1.iter().any(|f| inner(f.1)))
                    })
            }
            _ => false,
        }
    }

    /// Is it a container that could be left holding a view put into it? A window of bytes could not.
    pub(super) fn holds_views_inside(&self, t: Ty) -> bool {
        match self.typed.types.kind_of(t) {
            // Through `inout` a `str` itself can be replaced.
            TyKind::Str => true,
            TyKind::Iter(_) => false,
            TyKind::Slice(x) => self.holds_view(*x),
            _ => self.holds_view(t),
        }
    }

    /// Is the value itself a window onto something (not a container that may hold some)?
    fn is_window(&self, t: Ty) -> bool {
        match self.typed.types.kind_of(t) {
            TyKind::Str | TyKind::Slice(_) => true,
            TyKind::Adt(d, _) => {
                matches!(self.res.def(*d).name.as_str(), "strand" | "strand_mut")
            }
            _ => false,
        }
    }

    /// A window of a fixed array or a strand of a braid points into the value itself, even a plain one.
    fn points_inside(&self, t: Ty) -> bool {
        self.is_window(t) && !matches!(self.typed.types.kind_of(t), TyKind::Str)
    }

    /// What `e`, kept as a `want`, points into.
    pub(super) fn sources(&self, e: &Expr, want: Ty) -> Sources {
        let mut out = Sources::default();
        // Boxing a value as `any` keeps whatever it points into.
        let want = match self.typed.types.kind_of(want) {
            TyKind::Any(_) => self.ty_of(e).unwrap_or(want),
            _ => want,
        };
        if self.holds_view(want) {
            self.add_sources(e, want, &mut out);
        }
        out
    }

    fn add_sources(&self, e: &Expr, want: Ty, out: &mut Sources) {
        let e = Self::strip(e);
        let kind = self.typed.types.kind_of(want);
        // A value wrapped on the way in (`const h: str? = s`) is kept as what the option holds.
        if let (
            TyKind::Option(x),
            ExprKind::Name(_) | ExprKind::Field { .. } | ExprKind::Index { .. },
        ) = (kind, &e.kind)
        {
            let option = self
                .ty_of(e)
                .is_some_and(|t| matches!(self.typed.types.kind_of(t), TyKind::Option(_)));
            if !option {
                return self.add_sources(e, *x, out);
            }
        }
        match &e.kind {
            ExprKind::Block(b) | ExprKind::Unsafe(b) => {
                if let Some(t) = &b.tail {
                    self.add_sources(t, want, out);
                }
            }
            ExprKind::If(i) | ExprKind::Unless(i) => {
                if let Some(t) = &i.then.tail {
                    self.add_sources(t, want, out);
                }
                if let Some(el) = &i.else_ {
                    self.add_sources(el, want, out);
                }
            }
            ExprKind::Ternary { then, else_, .. } => {
                self.add_sources(then, want, out);
                self.add_sources(else_, want, out);
            }
            ExprKind::Switch(s) => {
                for arm in &s.arms {
                    if let Some(t) = &arm.body.tail {
                        self.add_sources(t, want, out);
                    }
                }
            }
            ExprKind::Binary {
                op: crate::token::Punct::QuestionQuestion,
                lhs,
                rhs,
            } => {
                self.add_sources(lhs, want, out);
                self.add_sources(rhs, want, out);
            }
            ExprKind::Try(i) => self.add_sources(i, want, out),
            ExprKind::Tuple(items) => {
                for (n, x) in items.iter().enumerate() {
                    let t = match kind {
                        TyKind::Tuple(ts) => ts.get(n).copied(),
                        _ => None,
                    };
                    self.add_part(x, t.or_else(|| self.ty_of(x)), out);
                }
            }
            ExprKind::List(items) | ExprKind::Set(items) => {
                for i in items {
                    let t = match kind {
                        TyKind::List(x) | TyKind::Set(x) | TyKind::Array(x, _) if !i.spread => {
                            Some(*x)
                        }
                        _ => None,
                    };
                    self.add_part(&i.value, t.or_else(|| self.ty_of(&i.value)), out);
                }
            }
            ExprKind::StructLit { fields, .. } => {
                for f in fields {
                    match f {
                        StructInit::Field(FieldInit {
                            name,
                            value: Some(v),
                        }) => {
                            let t = self.field_ty(want, self.text(name.span));
                            self.add_part(v, t.or_else(|| self.ty_of(v)), out);
                        }
                        StructInit::Field(FieldInit { name, value: None }) => {
                            if let Some(d) = self.def_at_use(name.span.start) {
                                for p in self.views.get(&d).into_iter().flatten() {
                                    out.add(p.clone());
                                }
                                let t = self.field_ty(want, self.text(name.span));
                                if t.is_some_and(|t| self.is_window(t)) && self.local_owns(d) {
                                    out.add(PlaceKey {
                                        root: d,
                                        segs: Vec::new(),
                                    });
                                }
                            }
                        }
                        StructInit::Spread(s) => self.add_sources(s, want, out),
                    }
                }
            }
            ExprKind::Name(_) | ExprKind::SelfValue => {
                let Some(p) = self.place_of(e) else { return };
                if let Some(held) = self.views.get(&p.root) {
                    for q in held {
                        out.add(q.clone());
                    }
                } else if self.owned.contains(&p.root)
                    || self.is_window(want) && (self.local_owns(p.root) || self.points_inside(want))
                {
                    out.add(p);
                }
            }
            ExprKind::Field { base, .. }
            | ExprKind::TupleIndex { base, .. }
            | ExprKind::Index { base, .. } => {
                let ety = self.ty_of(e);
                match self.place_of(e) {
                    Some(p) => {
                        let held = self.views.get(&p.root);
                        for q in held.into_iter().flatten() {
                            out.add(q.clone());
                        }
                        // A `string` part seen as a `str`, or a range of a list, points into the part itself.
                        let views_part = ety.is_some_and(|t| {
                            self.typed.may_own(t)
                                || matches!(self.typed.types.kind_of(t), TyKind::Slice(_))
                        });
                        let text_slice =
                            ety.is_some_and(|t| matches!(self.typed.types.kind_of(t), TyKind::Str));
                        if (views_part || (text_slice && held.is_none()))
                            && (self.local_owns(p.root) || self.points_inside(want))
                        {
                            out.add(p);
                        }
                    }
                    None => self.add_sources(base, want, out),
                }
            }
            ExprKind::Call { callee, args, .. } if self.is_constructor(callee) => {
                let case = match &Self::strip(callee).kind {
                    ExprKind::Name(id) => Some(self.text(id.span)),
                    _ => None,
                };
                for a in args {
                    let t = match (kind, case) {
                        (TyKind::Option(x) | TyKind::Box(x), _) => Some(*x),
                        (TyKind::Result(x, _), Some("ok")) => Some(*x),
                        (TyKind::Result(_, x), Some("err")) => Some(*x),
                        _ => None,
                    };
                    match t {
                        Some(t) => self.add_part(&a.value, Some(t), out),
                        // A case or an `obj` whose slot types are not looked up: it may keep a view of anything.
                        None => self.add_lent(&a.value, want, true, out),
                    }
                }
            }
            ExprKind::Call { .. } if self.box_get_base(e).is_some() => {
                if let Some(b) = self.box_get_base(e) {
                    self.add_sources(b, want, out);
                }
            }
            ExprKind::Call { callee, args, .. } => {
                // An iterator over owned values is its own copy; one over views is not.
                let strict = self
                    .ty_of(e)
                    .is_none_or(|t| match self.typed.types.kind_of(t) {
                        TyKind::Iter(x) => self.holds_view(*x),
                        _ => true,
                    });
                if !self.ty_of(e).is_some_and(|t| self.holds_view(t)) {
                    // An owned result seen as a view dies with the statement.
                    if self.is_window(want) && self.ty_owning(e) {
                        out.temp.get_or_insert(e.span);
                    }
                    return;
                }
                if let ExprKind::Field { base, name, .. } = &Self::strip(callee).kind {
                    if self.def_at_use(name.span.start).is_none() {
                        self.add_lent(base, want, strict, out);
                    }
                }
                for a in args {
                    // A `sink` view may be handed straight back, so it counts too. An owner given with
                    // `sink` goes into the result, unless the result is only a window on it.
                    if a.mode != Some(Mode::Sink) || self.is_window(want) {
                        self.add_lent(&a.value, want, strict, out);
                    } else {
                        self.add_held(&a.value, out);
                    }
                    // What a closure it is given points at may come back out (`xs.map(x ~> s[0..])`).
                    self.add_captured(&a.value, out);
                }
                self.add_captured(callee, out);
            }
            ExprKind::Str(_) if self.is_window(want) && self.ty_owning(e) => {
                if self.text(e.span).contains('#') {
                    out.temp.get_or_insert(e.span);
                }
            }
            ExprKind::Binary { .. } | ExprKind::Copy(_)
                if self.is_window(want) && self.ty_owning(e) =>
            {
                out.temp.get_or_insert(e.span);
            }
            // A copy of a container of views is a new container that points where the old one did.
            ExprKind::Copy(i) => self.add_sources(i, want, out),
            ExprKind::Loop(b) | ExprKind::While { body: b, .. } => {
                let mut found = Breaks(Vec::new());
                found.visit_block(b);
                for v in found.0 {
                    // The tree outlives the walk; the visitor trait just cannot say so.
                    let v: &Expr = unsafe { &*v };
                    self.add_sources(v, want, out);
                }
            }
            ExprKind::Labeled { body, .. } => self.add_sources(body, want, out),
            _ => {}
        }
    }

    /// What the views already in `e` point into.
    pub(super) fn add_held(&self, e: &Expr, out: &mut Sources) {
        let e = Self::strip(e);
        match self.place_of(e) {
            Some(p) => {
                for q in self.views.get(&p.root).into_iter().flatten() {
                    out.add(q.clone());
                }
            }
            None => {
                if let Some(t) = self.ty_of(e) {
                    if self.holds_view(t) {
                        self.add_sources(e, t, out);
                    }
                }
            }
        }
    }

    /// The variables a closure (written here, or held by a name) points at.
    pub(super) fn add_captured(&self, e: &Expr, out: &mut Sources) {
        let e = Self::strip(e);
        let roots = match &e.kind {
            ExprKind::Closure(_) => self.closure_looks_at.get(&e.span.start),
            ExprKind::Name(id) => self
                .def_at_use(id.span.start)
                .filter(|d| {
                    self.typed
                        .local_tys
                        .get(d)
                        .is_some_and(|t| matches!(self.typed.types.kind_of(*t), TyKind::Fn(..)))
                })
                .and_then(|d| self.looks_at.get(&d)),
            _ => None,
        };
        for &root in roots.into_iter().flatten() {
            out.add(PlaceKey {
                root,
                segs: Vec::new(),
            });
        }
    }

    fn add_part(&self, e: &Expr, want: Option<Ty>, out: &mut Sources) {
        if let Some(t) = want {
            if self.holds_view(t) {
                self.add_sources(e, t, out);
            }
        }
    }

    /// An argument (or receiver) a call was lent: a view it returns may point into it.
    pub(super) fn add_lent(&self, a: &Expr, want: Ty, strict: bool, out: &mut Sources) {
        let a = Self::strip(a);
        let Some(t) = self.ty_of(a) else { return };
        // An argument that is itself a view (`same(s[1..])`) passes on what it points into.
        if self.is_window(t) {
            return self.add_sources(a, t, out);
        }
        let owns = self.typed.may_own(t) || self.points_inside(want) && !self.holds_view(t);
        if !owns && !self.holds_view(t) {
            return;
        }
        match self.place_of(a) {
            Some(p) => {
                let held = self.views.get(&p.root);
                for q in held.into_iter().flatten() {
                    out.add(q.clone());
                }
                if owns
                    && (self.local_owns(p.root)
                        || self.points_inside(want) && self.is_local(p.root))
                    && !self.only_views(t)
                {
                    out.add(p);
                }
            }
            None if self.holds_view(t) => self.add_sources(a, t, out),
            None => {
                let literal =
                    matches!(&a.kind, ExprKind::Str(_)) && !self.text(a.span).contains('#');
                if matches!(
                    self.typed.types.kind_of(t),
                    TyKind::String | TyKind::List(_)
                ) && !literal
                    && strict
                {
                    out.temp.get_or_insert(a.span);
                }
            }
        }
    }

    /// A list or set of views: what comes out of it points where its views point, not into the list.
    fn only_views(&self, t: Ty) -> bool {
        match self.typed.types.kind_of(t) {
            TyKind::List(x) | TyKind::Set(x) => !self.typed.may_own(*x) && self.holds_view(*x),
            _ => false,
        }
    }

    fn field_ty(&self, t: Ty, name: &str) -> Option<Ty> {
        let TyKind::Adt(d, _) = self.typed.types.kind_of(t) else {
            return None;
        };
        self.typed
            .adts
            .get(d)?
            .fields
            .iter()
            .find(|(f, _)| self.res.def(*f).name == name)
            .map(|(_, t)| *t)
    }
}

/// The values the `break`s of a loop give it.
struct Breaks(Vec<*const Expr>);

impl Visitor for Breaks {
    fn visit_expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Break { value: Some(v), .. } => self.0.push(&**v),
            // A closure's own loops are not this one's.
            ExprKind::Closure(_) => return,
            _ => {}
        }
        visit::walk_expr(self, e);
    }
}
