use crate::ir::*;
use std::collections::{BTreeMap, BTreeSet};

struct Pending<'a> {
    names: Vec<&'a str>,
    literals: &'a BTreeMap<Vec<u8>, Callable>,
    used: BTreeSet<Vec<u8>>,
}
impl<'a> Pending<'a> {
    fn push(&mut self, n: &'a str) {
        self.names.push(n);
    }
}

// Folded data no longer needs its helpers; schema guards and rule bodies still do.
pub(crate) fn retain(module: &mut Module, exports: BTreeSet<String>) {
    let mut live = BTreeSet::new();
    let mut todo = Pending {
        names: exports.iter().map(String::as_str).collect(),
        literals: &module.literals,
        used: BTreeSet::new(),
    };
    fn ty<'a>(t: &'a Type, out: &mut Pending<'a>) {
        match t {
            Type::Name(q) if q.contains('.') => out.push(q),
            Type::List { list } => ty(list, out),
            Type::Dict { dict } => ty(&dict.value, out),
            Type::Tuple { tuple } => tuple.iter().for_each(|t| ty(t, out)),
            Type::Function { function } => function
                .params
                .iter()
                .chain([function.result.as_ref()])
                .for_each(|t| ty(t, out)),
            _ => (),
        }
    }
    fn value<'a>(v: &'a serde_json::Value, out: &mut Pending<'a>) {
        if let Some(raw) = v.get("styio/ir.Fn")
            && let Ok(key) = serde_json::to_vec(raw)
            && let Some(f) = out.literals.get(&key)
            && out.used.insert(key)
        {
            fields(&f.params, out);
            ty(&f.result, out);
            expr(&f.body, out);
            return;
        }
        if let Some(n) = v
            .get("styio/ir.FnRef")
            .and_then(|v| v.get("name"))
            .and_then(|v| v.as_str())
        {
            out.push(n);
        }
        match v {
            serde_json::Value::Array(a) => a.iter().for_each(|v| value(v, out)),
            serde_json::Value::Object(o) => o.values().for_each(|v| value(v, out)),
            _ => (),
        }
    }
    fn fields<'a>(fs: &'a [Field], out: &mut Pending<'a>) {
        for f in fs {
            ty(&f.ty, out);
            if let Some(v) = &f.default {
                value(v, out);
            }
            if let Some(g) = &f.guard {
                expr(g, out)
            }
        }
    }
    fn expr<'a>(e: &'a Expr, out: &mut Pending<'a>) {
        match &e.node {
            Node::PendingRange(bounds) => bounds.iter().for_each(|v| expr(v, out)),
            Node::Fn(f) => {
                if let Ok(key) = serde_json::to_vec(f) {
                    out.used.insert(key);
                }
                fields(&f.params, out);
                ty(&f.result, out);
                expr(&f.body, out);
            }
            Node::Lit { ty: t, value: v } => {
                ty(t, out);
                value(v, out);
            }
            Node::Param(_) | Node::Local(_) => (),
            Node::Field { of, .. } => expr(of, out),
            Node::FieldOr { of, fallback, .. } => {
                expr(of, out);
                expr(fallback, out)
            }
            Node::Record { ty: t, fields } => {
                ty(t, out);
                fields.values().for_each(|v| expr(v, out))
            }
            Node::Variant { tag, fields } => {
                out.push(tag.rsplit_once('.').unwrap().0);
                fields.values().for_each(|v| expr(v, out))
            }
            Node::List(xs) => xs.iter().for_each(|v| match v {
                Item::Item(e) | Item::Spread(e) => expr(e, out),
            }),
            Node::Update { of, fields, .. } => {
                expr(of, out);
                fields.values().for_each(|e| expr(e, out));
            }
            Node::Fmt(parts) => parts.iter().for_each(|p| {
                if let Part::Expr(e) = p {
                    expr(e, out)
                }
            }),
            Node::Recover { attempt, fallback } => {
                expr(attempt, out);
                expr(fallback, out);
            }
            Node::CallValue { function, args } => {
                expr(function, out);
                args.iter().for_each(|e| expr(e, out));
            }
            Node::Each { over, body, .. } => {
                expr(over, out);
                expr(body, out);
            }
            Node::Tuple(xs) => xs.iter().for_each(|v| expr(v, out)),
            Node::Dict { from, entries } => {
                if let Some(e) = from {
                    expr(e, out);
                }
                for (k, v) in entries {
                    expr(k, out);
                    expr(v, out)
                }
            }
            Node::Op { ty: t, args, .. } => {
                ty(t, out);
                args.iter().for_each(|v| expr(v, out))
            }
            Node::If { cond, then, other } => {
                expr(cond, out);
                expr(then, out);
                expr(other, out)
            }
            Node::Call { name, args, .. } => {
                out.push(name);
                args.iter().for_each(|v| expr(v, out))
            }
            Node::Match { on, arms } => {
                on.iter().for_each(|v| expr(v, out));
                for a in arms {
                    if let Some(g) = &a.guard {
                        expr(g, out)
                    }
                    expr(&a.body, out)
                }
            }
        }
    }
    while let Some(n) = todo.names.pop() {
        if !live.insert(n.to_owned()) {
            continue;
        }
        if let Some(t) = module.types.get(n) {
            match &t.shape {
                Shape::Record { fields: fs } => fields(fs, &mut todo),
                Shape::Sum { options, .. } => options.iter().for_each(|o| {
                    fields(&o.fields, &mut todo);
                    if let Some(t) = &o.untagged {
                        ty(t, &mut todo);
                    }
                }),
            }
        }
        if let Some(v) = module.values.get(n) {
            ty(&v.ty, &mut todo);
            value(&v.value, &mut todo);
        }
        if let Some(fs) = module.callables.get(n) {
            for f in fs {
                fields(&f.params, &mut todo);
                ty(&f.result, &mut todo);
                expr(&f.body, &mut todo)
            }
        }
    }
    let used = todo.used;
    module.literals.retain(|k, _| used.contains(k));
    module.types.retain(|q, _| live.contains(q));
    module.values.retain(|q, _| exports.contains(q));
    module.callables.retain(|q, _| live.contains(q));
}
