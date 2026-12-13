use crate::{
    MAX_BYTES, ORIGIN, Result, Span, depth,
    eval::{Eval, check_number, integer},
    ir::*,
    parser::{self as ast, AstExpr as A, DeclKind as D},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

type Scope = BTreeMap<String, (Type, bool)>;
type Typed = (Type, Expr);

// Only expressions that survive static evaluation need a wire representation.
// In particular, a private helper can use its formal parameters as endpoints.
fn finish_ranges(e: &mut Expr, meter: &mut Meter) -> Result<()> {
    let mut visit = |v: &mut Expr| finish_ranges(v, meter);
    match &mut e.node {
        Node::PendingRange(bounds) => {
            if !bounds.iter().all(constant) {
                return Err(e.at.error(
                    "ir-range",
                    "IR v1 cannot export a range with dynamic bounds",
                ));
            }
            let value = Eval {
                literals: &BTreeMap::new(),
                calls: &BTreeMap::new(),
                types: &BTreeMap::new(),
                meter,
            }
            .run(e)?;
            e.node = Node::Lit {
                ty: Type::list(Type::name("i64")),
                value,
            };
        }
        Node::Fn(_) | Node::Lit { .. } | Node::Local(_) | Node::Param(_) => (),
        Node::Field { of, .. } => visit(of)?,
        Node::FieldOr { of, fallback, .. }
        | Node::Recover {
            attempt: of,
            fallback,
        }
        | Node::Each {
            over: of,
            body: fallback,
            ..
        } => {
            visit(of)?;
            visit(fallback)?;
        }
        Node::Update { of, fields, .. } => {
            visit(of)?;
            fields.values_mut().try_for_each(visit)?;
        }
        Node::Record { fields, .. } | Node::Variant { fields, .. } => {
            fields.values_mut().try_for_each(visit)?
        }
        Node::List(items) => {
            for item in items {
                let (Item::Item(x) | Item::Spread(x)) = item;
                visit(x)?;
            }
        }
        Node::Dict { from, entries } => {
            if let Some(v) = from {
                visit(v)?;
            }
            for (k, v) in entries {
                visit(k)?;
                visit(v)?;
            }
        }
        Node::Fmt(parts) => {
            for part in parts {
                if let Part::Expr(v) = part {
                    visit(v)?;
                }
            }
        }
        Node::Tuple(args) | Node::Op { args, .. } | Node::Call { args, .. } => {
            args.iter_mut().try_for_each(visit)?
        }
        Node::CallValue { function, args } => {
            visit(function)?;
            args.iter_mut().try_for_each(visit)?;
        }
        Node::If { cond, then, other } => {
            visit(cond)?;
            visit(then)?;
            visit(other)?;
        }
        Node::Match { on, arms } => {
            on.iter_mut().try_for_each(&mut visit)?;
            for arm in arms {
                if let Some(g) = &mut arm.guard {
                    visit(g)?;
                }
                visit(&mut arm.body)?;
            }
        }
    }
    Ok(())
}
fn constant(e: &Expr) -> bool {
    match &e.node {
        Node::Lit { .. } => true,
        Node::Fmt(parts) => parts.iter().all(|part| match part {
            Part::Text(_) => true,
            Part::Expr(e) => constant(e),
        }),
        Node::Op { args, .. } => args.iter().all(constant),
        Node::Field { of, .. } => constant(of),
        _ => false,
    }
}
fn lit(ty: Type, value: Value, at: Span) -> Typed {
    (
        ty.clone(),
        Expr {
            at,
            node: Node::Lit { ty, value },
        },
    )
}
fn primitive(s: &str) -> bool {
    matches!(
        s,
        "bool" | "string" | "env_ref" | "secret_ref" | "f32" | "f64"
    ) || integer(&Type::name(s)).is_some()
        || crate::scalar::arity(s).is_some()
}

pub(crate) fn numeric(t: &Type) -> bool {
    integer(t).is_some() || matches!(t,Type::Name(n) if n=="f32"||n=="f64")
}

pub(crate) fn literal_base(
    m: &Module,
    t: &Type,
    meter: &mut Meter,
    at: Span,
) -> Result<Option<Type>> {
    if let Type::Name(q) = t
        && let Some(Shape::Sum { options, .. }) = m.types.get(q).map(|e| &e.shape)
        && let Some(v) = options.first().and_then(|o| o.literal.as_ref())
    {
        // Only an all-literal sum has a single unboxed base representation.
        for o in options {
            meter.step(at)?;
            if o.literal.is_none() {
                return Ok(None);
            }
        }
        return Ok(Some(Type::name(if v.is_string() {
            "string"
        } else {
            "i64"
        })));
    }
    Ok(None)
}
pub(crate) fn kind(t: &Type) -> &'static str {
    match t {
        Type::Name(n) if n == "string" => "string",
        Type::Name(n) if n == "bool" => "bool",
        t if numeric(t) => "number",
        Type::List { .. } | Type::Tuple { .. } => "list",
        Type::Dict { .. } => "dict",
        _ => "record",
    }
}
pub fn compile(id: &str, ast: &ast::Ast, imports: &[&crate::manifest::Loaded]) -> Result<Module> {
    let mut c = Checker {
        ast,
        m: Module {
            styio_ir: 1,
            edition: "2026".into(),
            module: id.into(),
            doc: ast.doc.clone(),
            types: BTreeMap::new(),
            values: BTreeMap::new(),
            callables: BTreeMap::new(),
            literals: BTreeMap::new(),
        },
        busy: BTreeSet::new(),
        stack: Vec::new(),
        tags: BTreeMap::new(),
        meter: Meter::default(),
        frames: 0,
        imports: BTreeMap::new(),
        pending: BTreeMap::new(),
    };
    let mut public_types = BTreeSet::new();
    for dep in imports {
        let m = &dep.module;
        for n in &dep.exports {
            let q = format!("{}.{n}", m.module);
            if let Some(at) = ast.groups.get(n) {
                return Err(at.error("duplicate", "group conflicts with an imported name"));
            }
            if ast.decls.contains_key(n) || c.imports.insert(n.clone(), q.clone()).is_some() {
                return Err(ast.imports[&m.module].error("import", "ambiguous imported name"));
            }
            if let Some((id, ty)) = m.types.get_key_value(&q) {
                public_types.insert(id.as_str());
                if let Shape::Sum { options, .. } = &ty.shape {
                    for o in options.iter().filter(|o| !o.tag.is_empty()) {
                        c.tags.entry(o.tag.clone()).or_default().push(n.clone());
                    }
                }
            } else if let Some(value) = m.values.get(&q) {
                // A dependency already checked its exported values. Carry their
                // type identities, not additional source names or private schemas.
                public_types.extend(nominal(&value.ty));
            }
        }
        c.meter.charge(m, ORIGIN)?;
        c.m.types.extend(m.types.clone());
        c.m.values.extend(m.values.clone());
        c.m.callables.extend(m.callables.clone());
        c.m.literals.extend(m.literals.clone());
    }
    for members in c.m.callables.values_mut() {
        for f in members {
            f.private = true;
        }
    }
    for (n, d) in &ast.decls {
        if let D::Record(_) | D::Sum(_) = &d.kind
            && primitive(n)
        {
            return Err(d.at.error("type", "cannot shadow a primitive type"));
        }
        if let D::Sum(opts) = &d.kind {
            let mut seen = BTreeSet::new();
            for o in opts {
                let t = &o.tag;
                if t.is_empty() {
                    continue;
                }
                if !seen.insert(t) {
                    return Err(o.at.error("duplicate", "duplicate variant tag"));
                }
                c.tags.entry(t.clone()).or_default().push(n.clone())
            }
        }
    }
    let mut complete = BTreeSet::new();
    let mut order = ast.decls.keys().collect::<Vec<_>>();
    order.sort_by_key(|n| ast.decls[*n].at.start);
    for n in &order {
        finite(ast, n, &mut BTreeSet::new(), &mut complete, 0)?
    }
    c.settings()?;
    let mut errors = vec![];
    for (n, at) in &ast.exports {
        if !ast.decls.contains_key(n) && !ast.groups.contains_key(n) {
            errors.push(at.error("export", format!("unknown export `{n}`")));
        }
    }
    for n in order {
        if let Err(err) = c.ensure(n) {
            c.busy.clear();
            c.stack.clear();
            errors.push(err);
        }
    }
    crate::diagnostics(errors)?;
    for (n, keys) in &ast.overloads {
        if keys.len() < 2 {
            continue;
        }
        let q = c.q(n);
        let members = keys
            .iter()
            .map(|key| c.m.callables.remove(&c.q(key)).unwrap().remove(0))
            .collect::<Vec<_>>();
        for (i, f) in members.iter().enumerate() {
            for g in &members[..i] {
                c.meter.step(ast.decls[&keys[i]].at)?;
                let required =
                    |f: &Callable| f.params.iter().take_while(|p| p.default.is_none()).count();
                let count = required(f).max(required(g));
                if count <= f.params.len().min(g.params.len())
                    && f.params
                        .iter()
                        .zip(&g.params)
                        .take(count)
                        .all(|(a, b)| a.ty == b.ty)
                {
                    return Err(ast.decls[&keys[i]]
                        .at
                        .error("overload", "indistinguishable signatures"));
                }
            }
        }
        c.m.callables.insert(q, members);
    }
    let exports: BTreeSet<_> = ast.exports.keys().map(|n| c.q(n)).collect();
    for (n, at) in &ast.exports {
        if let Some(v) = c.m.values.get(&c.q(n)) {
            for t in nominal(&v.ty) {
                if !exports.contains(t)
                    && !public_types.contains(t)
                    && !t
                        .strip_prefix(id)
                        .and_then(|s| s.strip_prefix(".StyioConfig_"))
                        .is_some_and(|root| ast.groups.contains_key(root))
                {
                    return Err(at.error("private-type", format!("export the value type `{t}`")));
                }
            }
        }
    }
    crate::reachable::retain(&mut c.m, exports);
    for f in c.m.callables.values_mut().flatten() {
        finish_ranges(&mut f.body, &mut c.meter)?;
    }
    Meter::size(&c.m, MAX_BYTES, ORIGIN)?;
    Ok(c.m)
}
fn nominal(t: &Type) -> Vec<&str> {
    match t {
        Type::Name(n) if n.contains('.') => vec![n],
        Type::List { list } => nominal(list),
        Type::Dict { dict } => nominal(&dict.value),
        Type::Tuple { tuple } => tuple.iter().flat_map(nominal).collect(),
        _ => Vec::new(),
    }
}
fn finite<'a>(
    ast: &'a ast::Ast,
    n: &'a str,
    path: &mut BTreeSet<&'a str>,
    done: &mut BTreeSet<&'a str>,
    d: usize,
) -> Result<()> {
    let Some(decl) = ast.decls.get(n) else {
        return Ok(());
    };
    if done.contains(n) {
        return Ok(());
    }
    depth(d, decl.at)?;
    if !path.insert(n) {
        return Err(decl.at.error("cycle", "direct recursive shape"));
    }
    let fields: Vec<_> = match &decl.kind {
        D::Record(fs) => fs.iter().collect(),
        D::Sum(os) => os.iter().flat_map(|o| &o.fields).collect(),
        _ => Vec::new(),
    };
    if let D::Sum(os) = &decl.kind {
        for o in os {
            if let Some(Type::Name(name)) = &o.untagged {
                finite(ast, name, path, done, d + 1)?;
            }
        }
    }
    for f in fields {
        if !f.optional {
            let mut ts = vec![&f.ty];
            while let Some(t) = ts.pop() {
                match t {
                    Type::Name(name) => finite(ast, name, path, done, d + 1)?,
                    Type::Tuple { tuple } => ts.extend(tuple),
                    _ => (),
                }
            }
        }
    }
    path.remove(n);
    done.insert(n);
    Ok(())
}

struct Checker<'a> {
    ast: &'a ast::Ast,
    m: Module,
    busy: BTreeSet<String>,
    stack: Vec<String>,
    tags: BTreeMap<String, Vec<String>>,
    imports: BTreeMap<String, String>,
    pending: BTreeMap<String, Fields<ValueEntry>>,
    meter: Meter,
    frames: usize,
}
impl Checker<'_> {
    fn settings(&mut self) -> Result<()> {
        let ast = self.ast;
        for (root, at) in &ast.groups {
            let schema = format!("StyioConfig_{root}");
            if schema.len() > crate::limits::MAX_IDENT_BYTES {
                return Err(at.error("size", "group name too long"));
            }
            if let Some(decl) = ast.decls.get(root) {
                let later = if decl.at.start > at.start {
                    decl.at
                } else {
                    *at
                };
                return Err(later.error("duplicate", "conflicting group name"));
            }
            if ast.decls.contains_key(&schema)
                || self.imports.contains_key(&schema)
                || ast.groups.contains_key(&schema)
            {
                return Err(at.error("duplicate", "conflicting group name"));
            }
        }
        for s in &ast.settings {
            let root = &s.root;
            if let Some(name) = &s.field {
                if self
                    .pending
                    .entry(root.clone())
                    .or_default()
                    .contains_key(name)
                {
                    return Err(s.at.error("duplicate", "repeated group field"));
                }
            } else if let Some(at) = ast.groups.get(root) {
                let later = if s.root_at.start > at.start {
                    s.root_at
                } else {
                    *at
                };
                return Err(later.error("duplicate", "conflicting group name"));
            } else if ast.decls.contains_key(root)
                || root
                    .strip_prefix("StyioConfig_")
                    .is_some_and(|n| ast.groups.contains_key(n))
                || self.m.values.contains_key(&self.q(root))
                || self.imports.contains_key(root)
            {
                return Err(s.root_at.error("duplicate", "conflicting helper name"));
            }
            let (ty, expr) = self.expr(&s.expr, None, &Scope::new(), 0)?;
            let entry = ValueEntry {
                ty,
                value: self.eval(&expr)?,
                doc: None,
            };
            if let Some(name) = &s.field {
                self.pending
                    .get_mut(root)
                    .unwrap()
                    .insert(name.clone(), entry);
            } else {
                self.m.values.insert(self.q(root), entry);
            }
        }
        // Publish only complete records. A field read during construction must
        // never capture a partial value under its eventual nominal type.
        for (root, entries) in std::mem::take(&mut self.pending) {
            let schema = self.q(&format!("StyioConfig_{root}"));
            let mut fields = Vec::with_capacity(entries.len());
            let mut values = serde_json::Map::new();
            for (name, v) in entries {
                fields.push(Field {
                    name: name.clone(),
                    ty: v.ty,
                    optional: false,
                    default: None,
                    guard: None,
                    doc: None,
                });
                values.insert(name, v.value);
            }
            self.m.types.insert(
                schema.clone(),
                TypeEntry {
                    shape: Shape::Record { fields },
                    doc: None,
                },
            );
            self.m.values.insert(
                self.q(&root),
                ValueEntry {
                    ty: Type::name(&schema),
                    value: Value::Object(values),
                    doc: None,
                },
            );
        }
        Ok(())
    }
    fn operand(&mut self, t: Type, at: Span) -> Result<Type> {
        if let Type::Name(q) = &t
            && !self.m.types.contains_key(q)
            && self.is_sum(self.short(q))
            && !self.busy.contains(q)
        {
            self.ensure(self.short(q))?;
        }
        Ok(literal_base(&self.m, &t, &mut self.meter, at)?.unwrap_or(t))
    }
    fn is_sum(&self, n: &str) -> bool {
        self.ast
            .decls
            .get(n)
            .is_some_and(|d| matches!(d.kind, D::Sum(_)))
            || self
                .m
                .types
                .get(&self.q(n))
                .is_some_and(|d| matches!(d.shape, Shape::Sum { .. }))
    }
    fn candidates(&self, n: &str) -> Vec<String> {
        self.ast
            .overloads
            .get(n)
            .cloned()
            .unwrap_or_else(|| vec![n.into(); self.m.callables.get(&self.q(n)).map_or(1, Vec::len)])
    }
    fn function(&self, n: &str, key: &str, i: usize) -> Option<&Callable> {
        self.m
            .callables
            .get(&self.q(key))?
            .get(if self.imports.contains_key(n) { i } else { 0 })
    }
    fn call(
        &mut self,
        n: &str,
        args: &ast::Args,
        scope: &Scope,
        d: usize,
        at: Span,
    ) -> Result<Typed> {
        let keys = self.candidates(n);
        let mut found = None;
        let mut error = None;
        for (i, key) in keys.iter().enumerate() {
            if let Some(ast::Decl {
                kind: D::Fn(ps, ..),
                ..
            }) = self.ast.decls.get(key)
                && keys.len() > 1
                && (args.len() > ps.len()
                    || args.len() < ps.iter().filter(|p| p.default.is_none()).count())
            {
                continue;
            }
            if keys.len() > 1 && self.busy.contains(&self.q(key)) {
                continue;
            }
            self.ensure(key)?;
            let f = self
                .function(n, key, i)
                .ok_or_else(|| at.error("call", "unknown callable"))?;
            let (params, ret) = (f.params.clone(), f.result.clone());
            self.meter.charge(&params, at)?;
            match self.arguments(&params, args, ArgMode::Function, scope, d, at) {
                Ok(args) => {
                    if found.is_some() {
                        return Err(at.error("overload", "ambiguous call"));
                    }
                    found = Some((
                        ret,
                        args.finish(at, |slots| Node::Call {
                            name: self.q(n),
                            member: (keys.len() > 1).then_some(i),
                            args: slots.into_values().collect(),
                        }),
                    ));
                }
                Err(e) => error = Some(e),
            }
        }
        found.ok_or_else(|| error.unwrap_or_else(|| at.error("overload", "no matching signature")))
    }
    fn q(&self, n: &str) -> String {
        if let Some(q) = self.imports.get(n) {
            return q.clone();
        }
        format!("{}.{n}", self.m.module)
    }
    fn short<'a>(&self, q: &'a str) -> &'a str {
        q.split_once('.').map_or(q, |x| x.1)
    }
    fn resolve(&mut self, t: &Type, at: Span) -> Result<Type> {
        Ok(match t {
            Type::Name(n) if primitive(n) => t.clone(),
            Type::Name(n)
                if self.m.types.contains_key(&self.q(n))
                    && !n
                        .strip_prefix("StyioConfig_")
                        .is_some_and(|root| self.ast.groups.contains_key(root)) =>
            {
                Type::Name(self.q(n))
            }
            Type::Function { function } => Type::Function {
                function: FunctionType {
                    params: function
                        .params
                        .iter()
                        .map(|t| self.resolve(t, at))
                        .collect::<Result<_>>()?,
                    result: Box::new(self.resolve(&function.result, at)?),
                },
            },
            Type::Name(n)
                if self
                    .ast
                    .decls
                    .get(n)
                    .is_some_and(|d| matches!(d.kind, D::Record(_) | D::Sum(_))) =>
            {
                let q = self.q(n);
                Type::Name(q)
            }
            Type::Name(n) => return Err(at.error("type", format!("unknown type `{n}`"))),
            Type::List { list } if !matches!(**list, Type::Function { .. }) => {
                Type::list(self.resolve(list, at)?)
            }
            Type::Dict { dict } if !matches!(*dict.value, Type::Function { .. }) => {
                Type::dict(self.resolve(&dict.value, at)?)
            }
            Type::List { .. } | Type::Dict { .. } => {
                return Err(at.error("type", "callable container is not a record"));
            }
            Type::Tuple { tuple } => Type::Tuple {
                tuple: tuple
                    .iter()
                    .map(|t| self.resolve(t, at))
                    .collect::<Result<_>>()?,
            },
            Type::OneOf { .. } => t.clone(),
        })
    }
    fn ensure(&mut self, n: &str) -> Result<()> {
        let q = self.q(n);
        if self.m.types.contains_key(&q)
            || self.m.values.contains_key(&q)
            || self.m.callables.contains_key(&q)
        {
            return Ok(());
        }
        let d = self
            .ast
            .decls
            .get(n)
            .ok_or_else(|| ORIGIN.error("name", "unknown declaration"))?;
        depth(self.stack.len(), d.at)?;
        if !self.busy.insert(q.clone()) {
            return Err(d.at.error("cycle", format!("recursive declaration `{n}`")));
        }
        self.stack.push(q.clone());
        match &d.kind {
            D::Record(fs) => {
                let fields = self.fields(fs)?;
                self.m.types.insert(
                    q.clone(),
                    TypeEntry {
                        shape: Shape::Record { fields },
                        doc: d.doc.clone(),
                    },
                );
            }
            D::Sum(os) => {
                let mut kinds = BTreeSet::new();
                let mut literals = BTreeSet::new();
                let mut base = None;
                let options = os
                    .iter()
                    .map(|o| {
                        let untagged = o
                            .untagged
                            .as_ref()
                            .map(|t| self.resolve(t, d.at))
                            .transpose()?;
                        if let Some(t) = &untagged
                            && (!kinds.insert(kind(t))
                                || base == Some(kind(t))
                                || t == &Type::name(&q))
                        {
                            return Err(d.at.error("overlap", "overlapping sum options"));
                        }
                        if let Some(v) = &o.literal {
                            let k = if v.is_string() { "string" } else { "number" };
                            if kinds.contains(k)
                                || base.is_some_and(|b| b != k)
                                || !literals.insert(v.to_string())
                                || v.is_f64()
                            {
                                return Err(d
                                    .at
                                    .error("overlap", "invalid or overlapping literals"));
                            }
                            base = Some(k);
                        }
                        Ok(OptionEntry {
                            tag: o.tag.clone(),
                            fields: self.fields(&o.fields)?,
                            literal: o.literal.clone(),
                            untagged,
                            doc: o.doc.clone(),
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                let ordered = options
                    .iter()
                    .all(|o| !o.tag.is_empty() && o.fields.is_empty());
                self.m.types.insert(
                    q.clone(),
                    TypeEntry {
                        shape: Shape::Sum { options, ordered },
                        doc: d.doc.clone(),
                    },
                );
            }
            D::Binding(t, x) => {
                let want = t.as_ref().map(|(at, t)| self.resolve(t, *at)).transpose()?;
                let (ty, e) = self.expr(x, want.as_ref(), &Scope::new(), 0)?;
                let value = self.eval(&e).map_err(|mut err| {
                    err.message = format!("{n}: {}", err.message);
                    err
                })?;
                self.m.values.insert(
                    q.clone(),
                    ValueEntry {
                        ty,
                        value,
                        doc: d.doc.clone(),
                    },
                );
            }
            D::Fn(ps, ret, body) => {
                let params = self.fields(ps)?;
                let scope = params
                    .iter()
                    .map(|p| (p.name.clone(), (p.ty.clone(), false)))
                    .collect();
                let ret = ret.as_ref().map(|t| self.resolve(t, d.at)).transpose()?;
                let (result, body) = self.expr(body, ret.as_ref(), &scope, 0)?;
                self.m.callables.insert(
                    q.clone(),
                    vec![Callable {
                        params,
                        result,
                        body,
                        doc: d.doc.clone(),
                        private: !self.ast.exports.contains_key(n.split('#').next().unwrap()),
                    }],
                );
            }
        }
        self.stack.pop();
        self.busy.remove(&q);
        Ok(())
    }
    fn fields(&mut self, fs: &[ast::Fld]) -> Result<Vec<Field>> {
        let mut inputs = Scope::new();
        let mut forbidden = Scope::new();
        for f in fs {
            let ty = self.resolve(&f.ty, f.at)?;
            inputs.insert(
                f.name.clone(),
                (if f.optional { Type::name("") } else { ty }, false),
            );
            forbidden.insert(f.name.clone(), (Type::name(""), false));
        }
        fs.iter()
            .map(|f| {
                let ty = self.resolve(&f.ty, f.at)?;
                let default = if let Some(x) = &f.default {
                    let (_, e) = self.expr(x, Some(&ty), &forbidden, 0)?;
                    Some(self.eval(&e)?)
                } else {
                    None
                };
                let mut guard = f
                    .guard
                    .as_ref()
                    .map(|g| {
                        self.expr(g, Some(&Type::name("bool")), &inputs, 0)
                            .map(|p| p.1)
                    })
                    .transpose()?;
                if let Some(g) = &mut guard {
                    finish_ranges(g, &mut self.meter)?;
                }
                Ok(Field {
                    name: f.name.clone(),
                    ty,
                    optional: f.optional,
                    default,
                    guard,
                    doc: f.doc.clone(),
                })
            })
            .collect()
    }
    fn eval(&mut self, e: &Expr) -> Result<Value> {
        Eval {
            literals: &self.m.literals,
            types: &self.m.types,
            calls: &self.m.callables,
            meter: &mut self.meter,
        }
        .run(e)
    }
    fn expr(
        &mut self,
        x: &ast::Expr,
        want: Option<&Type>,
        scope: &Scope,
        d: usize,
    ) -> Result<Typed> {
        depth(self.frames + self.stack.len(), x.at)?;
        self.frames += 1;
        let result = self.lower(x, want, scope, d);
        self.frames -= 1;
        result
    }
    fn lower(
        &mut self,
        x: &ast::Expr,
        want: Option<&Type>,
        scope: &Scope,
        d: usize,
    ) -> Result<Typed> {
        let at = x.at;
        depth(d + self.stack.len(), at)?;
        self.meter.step(at)?;
        let mut want = want;
        let mut wrap = None;
        let mut inner = None;
        if let Some(Type::Name(q)) = want {
            let n = self.short(q);
            if self
                .ast
                .decls
                .get(n)
                .is_some_and(|v| matches!(v.kind, D::Sum(_)))
                && !self.busy.contains(q)
            {
                self.ensure(n)?;
            }
            if let Some(TypeEntry {
                shape: Shape::Sum { options, .. },
                ..
            }) = self.m.types.get(q)
            {
                let k = match &x.kind {
                    A::Literal(v) if options.iter().any(|o| o.literal.as_ref() == Some(v)) => {
                        return Ok(lit(Type::name(q), v.clone(), at));
                    }
                    A::Literal(v) if v.is_string() => Some("string"),
                    A::Literal(v) if v.is_number() => Some("number"),
                    A::Literal(_) => Some("bool"),
                    A::Record(_) => Some("record"),
                    A::List(_) => Some("list"),
                    A::Dict(..) => Some("dict"),
                    _ => None,
                };
                inner = options
                    .iter()
                    .filter_map(|o| o.untagged.as_ref())
                    .find(|t| Some(kind(t)) == k)
                    .cloned();
                if inner.is_some() {
                    wrap = want;
                }
            }
        }
        if inner.is_some() {
            want = inner.as_ref();
        }
        let mut typed = match &x.kind {
            A::Each(..) | A::Let(..) => self.binding(x, want, scope, d)?,
            A::Function(ps, body) => self.literal_function(ps, body, want, d, at)?,
            A::Literal(_) | A::Ref(..) | A::Name(_) => self.atom(x, want, scope, d)?,
            A::Field(..) | A::Op("fallback" | "recover", _) | A::Format(_) => {
                self.access(x, want, scope, d)?
            }
            A::Update(..) | A::Spread(_) | A::Record(_) => self.record(x, want, scope, d)?,
            A::Call(..) => self.invoke(x, want, scope, d)?,
            A::Range(..) | A::List(_) | A::Tuple(_) | A::Dict(..) => {
                self.collection(x, want, scope, d)?
            }
            A::Op(..) | A::If(_) | A::Match(..) => self.operator(x, want, scope, d)?,
        };
        if let Some(Type::Name(w)) = want
            && matches!(w.as_str(), "i64" | "string")
            && Some(&typed.0) != want
        {
            typed.0 = self.operand(typed.0, at)?;
        }
        if let Some(w) = want
            && *w != typed.0
        {
            if let Type::Name(q) = w
                && let Some(TypeEntry {
                    shape: Shape::Sum { options, .. },
                    ..
                }) = self.m.types.get(q)
                && options
                    .iter()
                    .any(|o| o.untagged.as_ref() == Some(&typed.0))
            {
                return Ok((w.clone(), typed.1));
            }
            return Err(at.error("type", format!("expected {w:?}, found {:?}", typed.0)));
        }
        typed.0.check_depth(0, at)?;
        self.meter.charge(&typed.0, at)?;
        Ok(if let Some(t) = wrap {
            (t.clone(), typed.1)
        } else {
            typed
        })
    }

    fn literal_function(
        &mut self,
        ps: &[ast::Fld],
        body: &ast::Expr,
        want: Option<&Type>,
        d: usize,
        at: Span,
    ) -> Result<Typed> {
        let Some(Type::Function { function }) = want else {
            return Err(at.error("type", "literal function needs a monomorphic field type"));
        };
        let params = self.fields(ps)?;
        if !params.iter().map(|p| &p.ty).eq(&function.params) {
            return Err(at.error("type", "incompatible function parameters"));
        }
        let scope = params
            .iter()
            .map(|p| (p.name.clone(), (p.ty.clone(), false)))
            .collect();
        let (result, mut body) = self.expr(body, Some(&function.result), &scope, d + 1)?;
        finish_ranges(&mut body, &mut self.meter)?;
        let f = Callable {
            params,
            result,
            body,
            doc: None,
            private: false,
        };
        self.meter.charge(&f, at)?;
        let key = serde_json::to_vec(&f).map_err(|_| at.error("json", "invalid function"))?;
        self.m.literals.insert(key, f.clone());
        Ok((
            Type::Function {
                function: function.clone(),
            },
            Expr {
                at,
                node: Node::Fn(Box::new(f)),
            },
        ))
    }
    fn atom(
        &mut self,
        x: &ast::Expr,
        want: Option<&Type>,
        scope: &Scope,
        d: usize,
    ) -> Result<Typed> {
        let at = x.at;
        let node = |t, k| (t, Expr { at, node: k });
        Ok(match &x.kind {
            A::Literal(v) => {
                let t = if v.is_string() {
                    Type::name("string")
                } else if v.is_boolean() {
                    Type::name("bool")
                } else if v.is_f64() {
                    Type::name("f64")
                } else {
                    Type::name("i64")
                };
                let ty = match want {
                    Some(t @ Type::OneOf { one_of }) if one_of.contains(v) => t.clone(),
                    Some(t) if numeric(t) && v.is_number() => t.clone(),
                    _ => t,
                };
                let value = if numeric(&ty) {
                    check_number(v, &ty, at)?
                } else {
                    v.clone()
                };
                lit(ty, value, at)
            }
            A::Ref(env, name) => {
                let (ty, key) = if *env {
                    ("env_ref", "styio/resource.Env")
                } else {
                    ("secret_ref", "styio/resource.Secret")
                };
                lit(Type::name(ty), json!({(key):{"name":name}}), at)
            }
            A::Name(n) => {
                if let Some(q) = self.expected_tag(want, n) {
                    self.variant(&q, n, None, scope, d, at)?
                } else if let Some((ty, local)) = scope.get(n) {
                    if ty == &Type::name("") {
                        return Err(
                            at.error("field-scope", format!("field `{n}` is not available here"))
                        );
                    }
                    node(
                        ty.clone(),
                        if *local {
                            Node::Local(n.clone())
                        } else {
                            Node::Param(n.clone())
                        },
                    )
                } else if let Some(Type::Function { function }) = want {
                    let mut selected = None;
                    for (i, key) in self.candidates(n).iter().enumerate() {
                        self.ensure(key)?;
                        let Some(f) = self.function(n, key, i) else {
                            continue;
                        };
                        if f.params.iter().map(|p| &p.ty).eq(&function.params)
                            && f.result == *function.result
                            && selected.replace(i).is_some()
                        {
                            return Err(at.error("overload", "ambiguous function reference"));
                        }
                    }
                    let i = selected.ok_or_else(|| at.error("type", "no matching function"))?;
                    let mut reference = json!({"name":self.q(n)});
                    if self.candidates(n).len() > 1 {
                        reference["member"] = i.into();
                    }
                    lit(
                        Type::Function {
                            function: function.clone(),
                        },
                        json!({"styio/ir.FnRef":reference}),
                        at,
                    )
                } else if self.m.values.contains_key(&self.q(n))
                    || self
                        .ast
                        .decls
                        .get(n)
                        .is_some_and(|d| matches!(d.kind, D::Binding(..)))
                {
                    self.ensure(n)?;
                    let v = &self.m.values[&self.q(n)];
                    self.meter.charge(v, at)?;
                    lit(v.ty.clone(), v.value.clone(), at)
                } else {
                    let q = self.tag(n, at)?;
                    self.variant(&q, n, None, scope, d, at)?
                }
            }
            _ => unreachable!(),
        })
    }
    fn access(
        &mut self,
        x: &ast::Expr,
        want: Option<&Type>,
        scope: &Scope,
        d: usize,
    ) -> Result<Typed> {
        let at = x.at;
        let node = |t, k| (t, Expr { at, node: k });
        Ok(match &x.kind {
            A::Field(base, name, member) => {
                if let A::Name(root) = &base.kind
                    && !scope.contains_key(root)
                    && let Some(group) = self.pending.get(root)
                {
                    let entry = group.get(name).ok_or_else(|| {
                        member.error("unknown-field", "group field not yet defined")
                    })?;
                    self.meter.charge(entry, at)?;
                    return Ok(lit(entry.ty.clone(), entry.value.clone(), at));
                }
                if let A::Name(t) = &base.kind
                    && self.is_sum(t)
                {
                    self.variant(&self.q(t), name, None, scope, d, at)?
                } else {
                    self.field(base, name, None, scope, d, at)?
                }
            }
            A::Op("fallback", args) => {
                let A::Field(base, n, _) = &args[0].kind else {
                    return Err(at.error("field", "fallback requires optional field access"));
                };
                self.field(base, n, Some(&args[1]), scope, d, at)?
            }
            A::Op("recover", args) => {
                let (t, a) = self.expr(&args[0], want, scope, d + 1)?;
                let b = self.expr(&args[1], Some(&t), scope, d + 1)?.1;
                node(
                    t,
                    Node::Recover {
                        attempt: Box::new(a),
                        fallback: Box::new(b),
                    },
                )
            }
            A::Format(parts) => {
                let mut out = vec![];
                for part in parts {
                    out.push(match part {
                        ast::ResultPart::Text(s) => Part::Text(s.clone()),
                        ast::ResultPart::Expr(e) => {
                            let (t, v) = self.expr(e, None, scope, d + 1)?;
                            let t = self.operand(t, at)?;
                            if !numeric(&t) && t != Type::name("bool") && t != Type::name("string")
                            {
                                return Err(at.error("type", "not formattable"));
                            }
                            Part::Expr(v)
                        }
                    });
                }
                node(Type::name("string"), Node::Fmt(out))
            }
            _ => unreachable!(),
        })
    }
    fn record(
        &mut self,
        x: &ast::Expr,
        want: Option<&Type>,
        scope: &Scope,
        d: usize,
    ) -> Result<Typed> {
        let at = x.at;
        Ok(match &x.kind {
            A::Update(base, args) => {
                let (t, of) = self.expr(base, want, scope, d + 1)?;
                let Type::Name(owner) = &t else {
                    return Err(at.error("type", "expected record"));
                };
                let fs = self.record_fields(owner, at)?;
                let mut args = self.arguments(&fs, args, ArgMode::Update, scope, d, at)?;
                let of = if args.on.is_empty() { of } else { args.pin(of) };
                // The base precedes every override, including out-of-order labels.
                if !args.on.is_empty() {
                    args.on.rotate_right(1);
                    args.bind.rotate_right(1);
                }
                (
                    t.clone(),
                    args.finish(at, |fields| Node::Update {
                        of: Box::new(of),
                        fields,
                        owner: owner.clone(),
                    }),
                )
            }
            A::Spread(_) => return Err(at.error("syntax", "spread outside a collection")),
            A::Record(args) => {
                let Some(Type::Name(q)) = want else {
                    return Err(at.error("type", "record literal needs an expected nominal type"));
                };
                let fs = self.record_fields(q, at)?;
                let args = self.arguments(&fs, args, ArgMode::Record, scope, d, at)?;
                let ty = Type::name(q);
                (
                    ty.clone(),
                    args.finish(at, |fields| Node::Record { ty, fields }),
                )
            }
            _ => unreachable!(),
        })
    }
    fn invoke(
        &mut self,
        x: &ast::Expr,
        want: Option<&Type>,
        scope: &Scope,
        d: usize,
    ) -> Result<Typed> {
        let at = x.at;
        let node = |t, k| (t, Expr { at, node: k });
        Ok(match &x.kind {
            A::Call(c, args) => match &c.kind {
                A::Name(n) if self.expected_tag(want, n).is_some() => self.variant(
                    &self.expected_tag(want, n).unwrap(),
                    n,
                    Some(args),
                    scope,
                    d,
                    at,
                )?,
                A::Name(n)
                    if self.m.callables.contains_key(&self.q(n))
                        || self
                            .ast
                            .decls
                            .get(n)
                            .is_some_and(|d| matches!(d.kind, D::Fn(..))) =>
                {
                    self.call(n, args, scope, d, at)?
                }
                A::Name(n) if crate::scalar::arity(n).is_some() => {
                    if Some(args.len()) != crate::scalar::arity(n)
                        || args.iter().any(|a| a.0.is_some())
                    {
                        return Err(at.error("argument", "invalid constructor arguments"));
                    }
                    let args = args
                        .iter()
                        .map(|(_, x)| {
                            self.expr(x, Some(&Type::name("string")), scope, d + 1)
                                .map(|v| v.1)
                        })
                        .collect::<Result<Vec<_>>>()?;
                    let e = Node::Call {
                        name: format!("styio/{n}"),
                        member: None,
                        args,
                    };
                    let (ty, e) = node(Type::name(n), e);
                    if let Node::Call { args, .. } = &e.node
                        && args.iter().all(constant)
                    {
                        lit(ty, self.eval(&e)?, at)
                    } else {
                        (ty, e)
                    }
                }
                A::Name(n) if matches!(n.as_str(), "max" | "min") => {
                    if args.len() != 2 || args.iter().any(|a| a.0.is_some()) {
                        return Err(at.error("argument", "expected two operands"));
                    }
                    let (t, a) = self.expr(&args[0].1, want, scope, d + 1)?;
                    let t = self.operand(t, at)?;
                    let b = self.expr(&args[1].1, Some(&t), scope, d + 1)?.1;
                    if !numeric(&t)
                        && !matches!(&t,Type::Name(q) if self.m.types.get(q).is_some_and(|e|matches!(e.shape,Shape::Sum{ordered:true,..})))
                    {
                        return Err(at.error("type", "not ordered"));
                    }
                    node(
                        t.clone(),
                        Node::Op {
                            name: n.clone(),
                            ty: t,
                            args: vec![a, b],
                        },
                    )
                }
                A::Name(n) if !scope.contains_key(n) => {
                    let q = self.tag(n, at)?;
                    self.variant(&q, n, Some(args), scope, d, at)?
                }
                A::Field(base, tag, _) if matches!(&base.kind, A::Name(n) if self.is_sum(n)) => {
                    let A::Name(t) = &base.kind else {
                        unreachable!()
                    };
                    self.variant(&self.q(t), tag, Some(args), scope, d, at)?
                }
                _ => {
                    let (ty, function) = self.expr(c, None, scope, d + 1)?;
                    let Type::Function { function: sig } = ty else {
                        return Err(at.error("call", "expected callable"));
                    };
                    if sig.params.len() != args.len() || args.iter().any(|v| v.0.is_some()) {
                        return Err(
                            at.error("argument", "function values require positional arguments")
                        );
                    }
                    let args = args
                        .iter()
                        .zip(&sig.params)
                        .map(|((_, x), t)| self.expr(x, Some(t), scope, d + 1).map(|v| v.1))
                        .collect::<Result<_>>()?;
                    node(
                        *sig.result,
                        Node::CallValue {
                            function: Box::new(function),
                            args,
                        },
                    )
                }
            },
            _ => unreachable!(),
        })
    }
    fn collection(
        &mut self,
        x: &ast::Expr,
        want: Option<&Type>,
        scope: &Scope,
        d: usize,
    ) -> Result<Typed> {
        let at = x.at;
        let node = |t, k| (t, Expr { at, node: k });
        Ok(match &x.kind {
            A::Range(start, end) => {
                let ty = Type::name("i64");
                let a = self.expr(start, Some(&ty), scope, d + 1)?.1;
                let b = self.expr(end, Some(&ty), scope, d + 1)?.1;
                node(Type::list(ty), Node::PendingRange(Box::new([a, b])))
            }
            A::List(xs) => {
                let mut elem = match want {
                    Some(Type::List { list }) => Some((**list).clone()),
                    _ => None,
                };
                let mut items = Vec::new();
                for e in xs {
                    if let A::Spread(x) = &e.kind {
                        let (ty, v) =
                            self.expr(x, elem.clone().map(Type::list).as_ref(), scope, d + 1)?;
                        let Type::List { list } = ty else {
                            return Err(at.error("type", "expected list spread"));
                        };
                        elem.get_or_insert(*list);
                        items.push(Item::Spread(v));
                        continue;
                    }
                    let (t, v) = self.expr(e, elem.as_ref(), scope, d + 1)?;
                    elem.get_or_insert(t);
                    items.push(Item::Item(v));
                }
                node(
                    Type::list(
                        elem.ok_or_else(|| at.error("type", "empty list needs element type"))?,
                    ),
                    Node::List(items),
                )
            }
            A::Tuple(xs) => {
                let mut ts = Vec::new();
                let mut vs = Vec::new();
                for (i, e) in xs.iter().enumerate() {
                    let want = match want {
                        Some(Type::Tuple { tuple }) => tuple.get(i),
                        _ => None,
                    };
                    let (t, v) = self.expr(e, want, scope, d + 1)?;
                    ts.push(t);
                    vs.push(v)
                }
                node(Type::Tuple { tuple: ts }, Node::Tuple(vs))
            }
            A::Dict(base, xs) => {
                let mut elem = match want {
                    Some(Type::Dict { dict }) => Some((*dict.value).clone()),
                    _ => None,
                };
                let from = if let Some(x) = base {
                    let (t, v) = self.expr(x, want, scope, d + 1)?;
                    let Type::Dict { dict } = t else {
                        return Err(at.error("type", "expected dictionary"));
                    };
                    elem = Some(*dict.value);
                    Some(Box::new(v))
                } else {
                    None
                };
                let mut entries = Vec::new();
                for (k, v) in xs {
                    let (_, key) = self.expr(k, Some(&Type::name("string")), scope, d + 1)?;
                    let (t, val) = self.expr(v, elem.as_ref(), scope, d + 1)?;
                    elem.get_or_insert(t);
                    entries.push((key, val))
                }
                node(
                    Type::dict(
                        elem.ok_or_else(|| at.error("type", "empty dictionary needs value type"))?,
                    ),
                    Node::Dict { from, entries },
                )
            }
            _ => unreachable!(),
        })
    }
    fn binding(
        &mut self,
        x: &ast::Expr,
        want: Option<&Type>,
        scope: &Scope,
        d: usize,
    ) -> Result<Typed> {
        let at = x.at;
        let (source, name, body, each) = match &x.kind {
            A::Each(source, name, body) => (source, name, body, true),
            A::Let(name, source, body) => (source, name, body, false),
            _ => unreachable!(),
        };
        let (ty, over) = self.expr(source, None, scope, d + 1)?;
        let (item, expected) = if each {
            let item = match ty {
                Type::List { list } => *list,
                Type::Dict { dict } => Type::Tuple {
                    tuple: vec![*dict.key, *dict.value],
                },
                _ => return Err(at.error("type", "expected finite list or dictionary")),
            };
            (
                item,
                match want {
                    Some(Type::List { list }) => Some(list.as_ref()),
                    _ => None,
                },
            )
        } else {
            (ty, want)
        };
        let mut inner = scope.clone();
        inner.insert(name.clone(), (item, true));
        let (result, body) = self.expr(body, expected, &inner, d + 1)?;
        let bind = Pattern::Bind(name.clone());
        Ok(if each {
            (
                Type::list(result),
                Expr {
                    at,
                    node: Node::Each {
                        over: Box::new(over),
                        bind,
                        body: Box::new(body),
                    },
                },
            )
        } else {
            (result, sequence(at, vec![over], vec![bind], body))
        })
    }
    fn operator(
        &mut self,
        x: &ast::Expr,
        want: Option<&Type>,
        scope: &Scope,
        d: usize,
    ) -> Result<Typed> {
        let at = x.at;
        let node = |t, k| (t, Expr { at, node: k });
        Ok(match &x.kind {
            A::Op(op, args) => {
                let boolean = matches!(*op, "and" | "or" | "not");
                let compare = matches!(*op, "eq" | "ne" | "lt" | "le" | "gt" | "ge");
                let bool_ty = Type::name("bool");
                let arg_t = if boolean {
                    Some(&bool_ty)
                } else if compare {
                    None
                } else {
                    want
                };
                let (t, a) = self.expr(&args[0], arg_t, scope, d + 1)?;
                let t = self.operand(t, at)?;
                let mut vs = vec![a];
                if let Some(b) = args.get(1) {
                    vs.push(self.expr(b, Some(&t), scope, d + 1)?.1)
                }
                let op = if *op == "add" && t == Type::name("string") {
                    "concat"
                } else {
                    *op
                };
                let ordered = matches!(&t,Type::Name(q) if self.m.types.get(q).is_some_and(|t|matches!(t.shape,Shape::Sum{ordered:true,..})));
                let valid = match op {
                    "eq" | "ne" => {
                        numeric(&t) || t == Type::name("string") || t == bool_ty || ordered
                    }
                    "lt" | "le" | "gt" | "ge" => numeric(&t) || ordered,
                    "concat" => true,
                    _ => boolean || numeric(&t),
                };
                if !valid {
                    return Err(at.error("type", format!("invalid operand for `{op}`")));
                }
                let ret = if compare || boolean { bool_ty } else { t };
                node(
                    ret.clone(),
                    Node::Op {
                        name: op.into(),
                        ty: ret,
                        args: vs,
                    },
                )
            }
            A::If(v) => {
                let cond = self.expr(&v[0], Some(&Type::name("bool")), scope, d + 1)?.1;
                let (t, yes) = self.expr(&v[1], want, scope, d + 1)?;
                let no = self.expr(&v[2], Some(&t), scope, d + 1)?.1;
                node(
                    t,
                    Node::If {
                        cond: Box::new(cond),
                        then: Box::new(yes),
                        other: Box::new(no),
                    },
                )
            }
            A::Match(on, arms) => self.match_expr(on, arms, want, scope, d, at)?,
            _ => unreachable!(),
        })
    }
    fn record_fields(&mut self, q: &str, at: Span) -> Result<Vec<Field>> {
        let n = self.short(q);
        if !self
            .m
            .types
            .get(q)
            .is_some_and(|v| matches!(v.shape, Shape::Record { .. }))
            && !self
                .ast
                .decls
                .get(n)
                .is_some_and(|d| matches!(d.kind, D::Record(_)))
        {
            return Err(at.error("type", "expected nominal record"));
        }
        if !self.m.types.contains_key(q) {
            self.ensure(n)?;
        }
        let Some(Shape::Record { fields }) = self.m.types.get(q).map(|t| &t.shape) else {
            return Err(at.error("type", "unknown nominal record"));
        };
        self.meter.charge(fields, at)?;
        Ok(fields.clone())
    }
    fn field(
        &mut self,
        base: &ast::Expr,
        n: &str,
        fallback: Option<&ast::Expr>,
        scope: &Scope,
        d: usize,
        at: Span,
    ) -> Result<Typed> {
        let (t, v) = self.expr(base, None, scope, d + 1)?;
        let Type::Name(q) = t else {
            return Err(at.error("type", "field read requires record"));
        };
        if let Some(ty) = crate::scalar::field(&q, n) {
            let optional = q == "url" && matches!(n, "query" | "fragment");
            if optional != fallback.is_some() {
                return Err(at.error("optional", "optional URL field requires fallback"));
            }
            let of = Box::new(v);
            let name = n.into();
            let node = if let Some(x) = fallback {
                Node::FieldOr {
                    of,
                    name,
                    fallback: Box::new(self.expr(x, Some(&ty), scope, d + 1)?.1),
                }
            } else {
                Node::Field { of, name }
            };
            return Ok((ty, Expr { at, node }));
        }
        let fs = self.record_fields(&q, at)?;
        let f = fs
            .iter()
            .find(|f| f.name == n)
            .ok_or_else(|| at.error("unknown-field", format!("unknown field `{n}`")))?;
        if f.optional != fallback.is_some() {
            return Err(at.error(
                "optional",
                "optional fields require an immediate fallback; required fields do not",
            ));
        }
        let of = Box::new(v);
        let name = n.into();
        let node = if let Some(x) = fallback {
            Node::FieldOr {
                of,
                name,
                fallback: Box::new(self.expr(x, Some(&f.ty), scope, d + 1)?.1),
            }
        } else {
            Node::Field { of, name }
        };
        Ok((f.ty.clone(), Expr { at, node }))
    }
    fn expected_tag(&self, w: Option<&Type>, tag: &str) -> Option<String> {
        let Some(Type::Name(q)) = w else { return None };
        self.tags
            .get(tag)?
            .iter()
            .any(|n| self.q(n) == *q)
            .then(|| q.clone())
    }
    fn tag(&self, tag: &str, at: Span) -> Result<String> {
        match self.tags.get(tag).map(Vec::as_slice) {
            Some([n]) => Ok(self.q(n)),
            Some(_) => Err(at.error("ambiguous-tag", "qualify the variant tag")),
            _ => Err(at.error("name", format!("unknown name `{tag}`"))),
        }
    }
    fn variant(
        &mut self,
        q: &str,
        tag: &str,
        args: Option<&ast::Args>,
        scope: &Scope,
        d: usize,
        at: Span,
    ) -> Result<Typed> {
        let n = self.short(q);
        if !self.is_sum(n) {
            return Err(at.error("type", "expected sum type"));
        }
        self.ensure(n)?;
        let Some(Shape::Sum { options, .. }) = self.m.types.get(q).map(|t| &t.shape) else {
            return Err(at.error("type", "unknown sum"));
        };
        let f = &options
            .iter()
            .find(|o| o.tag == tag)
            .ok_or_else(|| at.error("tag", format!("unknown variant `{tag}`")))?
            .fields;
        if f.is_empty() != args.is_none() {
            return Err(at.error(
                "payload",
                "unit tag takes no payload; payload tag requires parentheses",
            ));
        }
        self.meter.charge(f, at)?;
        let fs = f.clone();
        let args = if let Some(args) = args {
            self.arguments(&fs, args, ArgMode::Variant, scope, d, at)?
        } else {
            Arguments::default()
        };
        Ok((
            Type::name(q),
            args.finish(at, |fields| Node::Variant {
                tag: format!("{q}.{tag}"),
                fields,
            }),
        ))
    }
    fn arguments(
        &mut self,
        fields: &[Field],
        args: &ast::Args,
        mode: ArgMode,
        scope: &Scope,
        d: usize,
        at: Span,
    ) -> Result<Arguments> {
        let names: BTreeMap<_, _> = fields
            .iter()
            .enumerate()
            .map(|(i, f)| (f.name.as_str(), i))
            .collect();
        let mut by_name = Fields::new();
        let mut named = false;
        for (i, (label, x)) in args.iter().enumerate() {
            let (n, span) = if let Some(label) = label {
                // The parser cannot distinguish a function from a sum constructor.
                if let Some(eq) = label.equals
                    && !matches!(mode, ArgMode::Function)
                {
                    return Err(crate::lexer::unexpected(eq));
                }
                named = true;
                (label.name.as_str(), label.at)
            } else {
                if named
                    || matches!(mode, ArgMode::Record | ArgMode::Update)
                    || matches!(mode, ArgMode::Variant) && fields.len() != 1
                {
                    return Err(x.at.error("argument", "expected named argument"));
                }
                (
                    fields
                        .get(i)
                        .ok_or_else(|| x.at.error("argument", "too many arguments"))?
                        .name
                        .as_str(),
                    x.at,
                )
            };
            let index = *names.get(n).ok_or_else(|| {
                span.error("unknown-field", format!("unknown field or parameter `{n}`"))
            })?;
            if by_name.insert(n.to_owned(), (x, index)).is_some() {
                return Err(span.error("duplicate", format!("duplicate argument `{n}`")));
            }
        }
        let reordered = !by_name.values().map(|(_, i)| i).is_sorted();
        let mut out = Arguments::default();
        let mut explicit = BTreeMap::new();
        for (name, (x, index)) in by_name {
            let (t, mut e) = self.expr(x, Some(&fields[index].ty), scope, d + 1)?;
            if reordered {
                if matches!(&e.node,Node::List(v) if v.is_empty()) {
                    e = lit(t, json!([]), x.at).1;
                } else if matches!(&e.node,Node::Dict{from:None,entries} if entries.is_empty()) {
                    e = lit(t, json!({}), x.at).1;
                }
                e = out.pin(e);
            }
            explicit.insert(name, e);
        }
        for f in fields {
            let v = if let Some(e) = explicit.remove(&f.name) {
                e
            } else if matches!(mode, ArgMode::Update) {
                continue;
            } else if let Some(v) = &f.default {
                self.meter.charge(v, at)?;
                lit(f.ty.clone(), v.clone(), at).1
            } else if f.optional {
                continue;
            } else {
                return Err(at.error("missing-field", format!("missing `{}`", f.name)));
            };
            out.slots.insert(f.name.clone(), v);
        }
        Ok(out)
    }
}
// A single irrefutable match evaluates inputs once in source order. Only its
// local reads move into declaration order, even after a JSON round trip.
#[derive(Default)]
struct Arguments {
    on: Vec<Expr>,
    bind: Vec<Pattern>,
    slots: Fields<Expr>,
}
impl Arguments {
    fn pin(&mut self, e: Expr) -> Expr {
        let at = e.at;
        let name = format!("_slot{}", self.on.len());
        self.on.push(e);
        self.bind.push(Pattern::Bind(name.clone()));
        Expr {
            at,
            node: Node::Local(name),
        }
    }
    fn finish(self, at: Span, make: impl FnOnce(Fields<Expr>) -> Node) -> Expr {
        let body = Expr {
            at,
            node: make(self.slots),
        };
        if self.on.is_empty() {
            body
        } else {
            sequence(at, self.on, self.bind, body)
        }
    }
}
fn sequence(at: Span, on: Vec<Expr>, bind: Vec<Pattern>, body: Expr) -> Expr {
    Expr {
        at,
        node: Node::Match {
            on,
            arms: vec![Arm {
                alts: vec![bind],
                guard: None,
                body,
            }],
        },
    }
}
#[derive(Clone, Copy)]
enum ArgMode {
    Update,
    Record,
    Function,
    Variant,
}
impl Checker<'_> {
    fn match_expr(
        &mut self,
        on: &[ast::Expr],
        arms: &[ast::Arm],
        want: Option<&Type>,
        scope: &Scope,
        d: usize,
        at: Span,
    ) -> Result<Typed> {
        let mut types = Vec::new();
        let mut scrutinees = Vec::new();
        for x in on {
            let (t, v) = self.expr(x, None, scope, d + 1)?;
            types.push(t);
            scrutinees.push(v)
        }
        let mut result = want.cloned();
        let mut lowered = Vec::new();
        // A non-literal arm can supply an integer width. Literal-only matches
        // still default and diagnose incompatible literals in source order.
        let leading = arms
            .iter()
            .take_while(
                |arm| matches!(&arm.body.kind, A::Literal(v) if v.is_number() && !v.is_f64()),
            )
            .count();
        let contextual = want.is_none()
            && arms
                .get(leading)
                .is_some_and(|arm| !matches!(arm.body.kind, A::Literal(_)));
        let mut pending = Vec::new();
        for (i, arm) in arms.iter().enumerate() {
            let mut alts = Vec::new();
            let mut bindings = None;
            for alt in &arm.alts {
                let mut bound = Scope::new();
                let ps = alt
                    .iter()
                    .zip(&types)
                    .map(|(p, t)| self.pattern(p, t, &mut bound, false))
                    .collect::<Result<Vec<_>>>()?;
                if bindings.as_ref().is_some_and(|s| s != &bound) {
                    return Err(alt[0]
                        .at
                        .error("pattern", "alternatives must bind the same names and types"));
                }
                bindings = Some(bound);
                alts.push(ps)
            }
            let bindings = bindings.unwrap_or_default();
            let expanded;
            let arm_scope = if bindings.is_empty() {
                scope
            } else {
                self.meter.charge(scope, at)?;
                expanded = scope
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .chain(bindings)
                    .collect();
                &expanded
            };
            let guard = arm
                .guard
                .as_ref()
                .map(|x| {
                    self.expr(x, Some(&Type::name("bool")), arm_scope, d + 1)
                        .map(|p| p.1)
                })
                .transpose()?;
            if contextual && i < leading {
                pending.push((alts, guard, &arm.body));
                continue;
            }
            let (t, body) = self.expr(&arm.body, result.as_ref(), arm_scope, d + 1)?;
            if !pending.is_empty() && integer(&t).is_none() {
                return Err(arm
                    .body
                    .at
                    .error("type", format!("expected an integer, found {t:?}")));
            }
            for (alts, guard, literal) in pending.drain(..) {
                let body = self.expr(literal, Some(&t), scope, d + 1)?.1;
                lowered.push(Arm { alts, guard, body });
            }
            result.get_or_insert(t);
            lowered.push(Arm { alts, guard, body });
        }
        let ty = result.ok_or_else(|| at.error("match", "empty match"))?;
        self.coverage(&types, &lowered, at)?;
        Ok((
            ty,
            Expr {
                at,
                node: Node::Match {
                    on: scrutinees,
                    arms: lowered,
                },
            },
        ))
    }
    fn pattern(
        &mut self,
        p: &ast::Pat,
        t: &Type,
        bound: &mut Scope,
        field: bool,
    ) -> Result<Pattern> {
        use ast::PatKind as P;
        let at = p.at;
        if let Type::Name(q) = t
            && self.is_sum(self.short(q))
        {
            self.ensure(self.short(q))?;
        }
        let options = match t {
            Type::Name(q) => self.m.types.get(q).and_then(|v| match &v.shape {
                Shape::Sum { options, .. } => Some(options),
                _ => None,
            }),
            _ => None,
        };
        let bind = |name: &String, ty: Type, bound: &mut Scope| -> Result<()> {
            if bound.insert(name.clone(), (ty, true)).is_some() {
                return Err(at.error("duplicate", "repeated binding"));
            }
            Ok(())
        };
        let bad = || at.error("pattern", "incompatible pattern");
        match &p.kind {
            P::Any => Ok(Pattern::Any {}),
            P::Lit(v) => {
                if numeric(t) {
                    check_number(v, t, at)?;
                } else if !(t == &Type::name("string") && v.is_string()
                    || t == &Type::name("bool") && v.is_boolean()
                    || matches!(t,Type::OneOf{one_of} if one_of.contains(v))
                    || options.is_some_and(|os| os.iter().any(|o| o.literal.as_ref() == Some(v))))
                {
                    return Err(bad());
                }
                Ok(Pattern::Lit(v.clone()))
            }
            P::Is(name, ty) => {
                let ty = self.resolve(ty, at)?;
                if !matches!(t,Type::Name(q) if self.m.types.get(q).is_some_and(|v|matches!(&v.shape,Shape::Sum{options,..} if options.iter().any(|o|o.untagged.as_ref()==Some(&ty)))))
                {
                    return Err(bad());
                }
                bind(name, ty.clone(), bound)?;
                Ok(Pattern::Is {
                    ty,
                    bind: name.clone(),
                })
            }
            P::List(items) => {
                let Type::List { list } = t else {
                    return Err(bad());
                };
                Ok(Pattern::List(
                    items
                        .iter()
                        .map(|p| self.pattern(p, list, bound, false))
                        .collect::<Result<_>>()?,
                ))
            }
            P::Tuple(items) => {
                if let Type::Name(q) = t {
                    let fields = self.record_fields(q, at)?;
                    let pairs = items
                        .iter()
                        .map(|p| {
                            if let P::Name(n) = &p.kind {
                                Ok((
                                    n.clone(),
                                    ast::Pat {
                                        at: p.at,
                                        kind: P::Name(n.clone()),
                                    },
                                ))
                            } else {
                                Err(bad())
                            }
                        })
                        .collect::<Result<Vec<_>>>()?;
                    return Ok(Pattern::Record {
                        fields: self.pattern_fields(&fields, &pairs, false, bound, at)?,
                        rest: false,
                    });
                }
                let Type::Tuple { tuple } = t else {
                    return Err(bad());
                };
                if tuple.len() != items.len() {
                    return Err(bad());
                }
                Ok(Pattern::Tuple(
                    items
                        .iter()
                        .zip(tuple)
                        .map(|(p, t)| self.pattern(p, t, bound, false))
                        .collect::<Result<_>>()?,
                ))
            }
            P::Record(pairs, rest) => {
                let Type::Name(q) = t else {
                    return Err(bad());
                };
                let fields = self.record_fields(q, at)?;
                Ok(Pattern::Record {
                    fields: self.pattern_fields(&fields, pairs, *rest, bound, at)?,
                    rest: *rest,
                })
            }
            P::Name(n)
                if !n.contains('.')
                    && !options.is_some_and(|os| os.iter().any(|o| o.tag == *n)) =>
            {
                if !field && options.is_some_and(|os| os.iter().any(|o| !o.tag.is_empty())) {
                    return Err(at.error("pattern", format!("unknown tag `{n}` for {t:?}")));
                }
                bind(n, t.clone(), bound)?;
                Ok(Pattern::Bind(n.clone()))
            }
            P::Name(n) | P::Tag(n, ..) => {
                let Type::Name(q) = t else {
                    return Err(bad());
                };
                let tag = if let Some((owner, tag)) = n.split_once('.') {
                    if self.q(owner) != *q {
                        return Err(bad());
                    }
                    tag
                } else {
                    n
                };
                let fs = &options
                    .and_then(|os| os.iter().find(|o| o.tag == tag))
                    .ok_or_else(bad)?
                    .fields;
                let (pairs, rest) = match &p.kind {
                    P::Tag(_, pairs, r) if !fs.is_empty() => (pairs.as_slice(), *r),
                    P::Name(_) => ([].as_slice(), false),
                    _ => return Err(bad()),
                };
                let fs = fs.clone();
                Ok(Pattern::Tag {
                    tag: format!("{q}.{tag}"),
                    fields: self.pattern_fields(&fs, pairs, rest, bound, at)?,
                    rest,
                })
            }
        }
    }
    fn pattern_fields(
        &mut self,
        fs: &[Field],
        pairs: &[(String, ast::Pat)],
        rest: bool,
        bound: &mut Scope,
        at: Span,
    ) -> Result<Fields<Pattern>> {
        let mut out = Fields::new();
        for f in fs {
            if let Some((_, p)) = pairs.iter().find(|(n, _)| *n == f.name) {
                if f.optional {
                    return Err(at.error("pattern", "optional fields require .."));
                }
                out.insert(f.name.clone(), self.pattern(p, &f.ty, bound, true)?);
            } else if !rest {
                return Err(at.error("pattern", "missing field pattern"));
            }
        }
        if pairs.len() != out.len() {
            return Err(at.error("pattern", "unknown or repeated field"));
        }
        Ok(out)
    }
    fn coverage(&mut self, types: &[Type], arms: &[Arm], at: Span) -> Result<()> {
        for t in types {
            if let Type::Name(q) = t
                && self.is_sum(self.short(q))
            {
                self.ensure(self.short(q))?;
            }
        }
        crate::coverage::check(&self.m.types, types, arms, at, &mut self.meter)
    }
}
