use crate::{Result, Span, ir::*, scalar};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

#[cfg(test)]
mod traces;

pub(crate) fn integer(t: &Type) -> Option<(i128, i128)> {
    let Type::Name(s) = t else { return None };
    let bits = match s.as_str() {
        "i8" | "u8" => 8,
        "i16" | "u16" => 16,
        "i32" | "u32" => 32,
        "i64" | "u64" => 64,
        "i128" => return Some((i128::MIN, i128::MAX)),
        "u128" => return Some((0, i128::MAX)),
        _ => return None,
    };
    Some(if s.starts_with('u') {
        (0, (1i128 << bits) - 1)
    } else {
        (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
    })
}
pub(crate) fn num(v: &Value) -> Option<i128> {
    v.as_number()?.as_i128()
}
fn unsigned(v: &Value) -> Option<u128> {
    v.as_number()?.as_u128()
}
pub(crate) fn checked(n: i128, t: &Type, at: Span) -> Result<Value> {
    if integer(t).is_some_and(|(lo, hi)| (lo..=hi).contains(&n)) {
        Ok(n.into())
    } else {
        Err(at.error("integer-range", "integer outside declared range"))
    }
}
fn float(n: f64, at: Span) -> Result<Value> {
    if !n.is_finite() {
        return Err(at.error("float-range", "expected a finite float"));
    }
    ryu_js::Buffer::new()
        .format_finite(n)
        .parse::<serde_json::Number>()
        .map(Value::Number)
        .map_err(|_| at.error("float-range", "invalid float"))
}
pub(crate) fn check_number(v: &Value, t: &Type, at: Span) -> Result<Value> {
    let range = || at.error("integer-range", "integer outside declared range");
    match t {
        Type::Name(n) if n == "u128" => unsigned(v).map(Value::from).ok_or_else(range),
        Type::Name(n) if n == "f32" || n == "f64" => {
            let s = v
                .as_number()
                .ok_or_else(|| at.error("type", "expected a number"))?
                .as_str();
            let x = if n == "f32" {
                s.parse::<f32>().map(f64::from)
            } else {
                s.parse::<f64>()
            };
            float(x.map_err(|_| at.error("float-range", "invalid float"))?, at)
        }
        _ => checked(num(v).ok_or_else(range)?, t, at),
    }
}
fn arithmetic(
    op: &str,
    ty: &Type,
    a: &Value,
    b: Option<&Value>,
    at: Span,
    runtime: bool,
) -> Result<Value> {
    let invalid = || at.error("type", "invalid numeric operand");
    let error = || at.error("arithmetic", "overflow or division by zero");
    macro_rules! calculate {
        ($x:expr,$y:expr) => {{
            let x = $x;
            if op == "neg" {
                x.checked_neg()
            } else {
                let y = $y;
                match op {
                    "add" => x.checked_add(y),
                    "sub" => x.checked_sub(y),
                    "mul" => x.checked_mul(y),
                    "div" => x.checked_div(y),
                    "rem" => x.checked_rem(y),
                    _ => return Err(at.error("operator", "unknown arithmetic operator")),
                }
            }
            .ok_or_else(error)?
        }};
    }
    macro_rules! floating {
        ($kind:ty) => {{
            let x = a.as_f64().ok_or_else(invalid)? as $kind;
            let z = if op == "neg" {
                -x
            } else {
                let y = b.and_then(Value::as_f64).ok_or_else(invalid)? as $kind;
                match op {
                    "add" => x + y,
                    "sub" => x - y,
                    "mul" => x * y,
                    "div" => x / y,
                    "rem" => x % y,
                    _ => return Err(at.error("operator", "unknown arithmetic operator")),
                }
            };
            if !z.is_finite() {
                return Err(error());
            }
            float(f64::from(z), at)
        }};
    }
    match ty {
        Type::Name(n) if n == "u128" => Ok(Value::from(calculate!(
            unsigned(a).ok_or_else(invalid)?,
            b.and_then(unsigned).ok_or_else(invalid)?
        ))),
        Type::Name(n) if n == "f32" => floating!(f32),
        Type::Name(n) if n == "f64" => floating!(f64),
        // Constant operands already fit their types. An out-of-range result
        // is an operation failure; runtime callers retain the range diagnostic.
        _ => checked(
            calculate!(
                num(a).ok_or_else(invalid)?,
                b.and_then(num).ok_or_else(invalid)?
            ),
            ty,
            at,
        )
        .map_err(|range| if runtime { range } else { error() }),
    }
}
fn tick(meter: &mut Meter, d: usize, at: Span) -> Result<()> {
    if d > meter.depth {
        return Err(at.error("depth", "nesting or dependency depth exceeded"));
    }
    meter.step(at)
}
pub(crate) struct Eval<'a> {
    pub literals: &'a BTreeMap<Vec<u8>, Callable>,
    pub calls: &'a BTreeMap<String, Vec<Callable>>,
    pub types: &'a BTreeMap<String, TypeEntry>,
    pub meter: &'a mut Meter,
}
type Frame<'a> = BTreeMap<&'a str, &'a Value>;
impl Eval<'_> {
    #[cfg(feature = "eval")]
    pub fn invoke(&mut self, f: &Callable, args: &[Value]) -> Result<Value> {
        self.call(f, args, 0, true)
    }
    fn call(&mut self, f: &Callable, args: &[Value], d: usize, runtime: bool) -> Result<Value> {
        if f.params.len() != args.len() {
            return Err(f.body.at.error("call", "wrong argument count"));
        }
        let frame = f.params.iter().map(|p| p.name.as_str()).zip(args).collect();
        self.eval(&f.body, &frame, &Frame::new(), d, runtime)
    }
    fn named(
        &mut self,
        name: &str,
        member: Option<usize>,
        args: &[Value],
        at: Span,
        d: usize,
        runtime: bool,
    ) -> Result<Value> {
        let f = self
            .calls
            .get(name)
            .and_then(|set| match member {
                Some(index) => set.get(index),
                None if set.len() == 1 => set.first(),
                None => None,
            })
            // During constant folding, overloads still have individual dependency keys.
            .or_else(|| {
                let index = member?;
                (!runtime && index > 0)
                    .then(|| self.calls.get(&format!("{name}#{index}"))?.first())
                    .flatten()
            })
            .ok_or_else(|| at.error("call", "unknown callable or overload"))?;
        self.call(f, args, d, runtime)
    }
    fn construct(
        &mut self,
        e: &Expr,
        mut obj: Map<String, Value>,
        d: usize,
        runtime: bool,
    ) -> Result<Value> {
        let invalid = || e.at.error("type", "invalid record or variant schema");
        let schema = match &e.node {
            Node::Record {
                ty: Type::Name(owner),
                ..
            }
            | Node::Update { owner, .. } => {
                let Some(Shape::Record { fields }) = self.types.get(owner).map(|t| &t.shape) else {
                    return Err(invalid());
                };
                fields
            }
            Node::Variant { tag, .. } => {
                let (owner, name) = tag.rsplit_once('.').ok_or_else(invalid)?;
                let Some(Shape::Sum { options, .. }) = self.types.get(owner).map(|t| &t.shape)
                else {
                    return Err(invalid());
                };
                &options
                    .iter()
                    .find(|o| o.tag == name)
                    .ok_or_else(invalid)?
                    .fields
            }
            _ => return Err(invalid()),
        };
        let mut ordered = Map::new();
        for field in schema {
            self.meter.step(e.at)?;
            if let Some((key, value)) = obj.swap_remove_entry(&field.name) {
                self.meter.charge(&key, e.at)?;
                ordered.insert(key, value);
            } else if let Some(default) = &field.default {
                self.meter.charge(&field.name, e.at)?;
                self.meter.charge(default, e.at)?;
                ordered.insert(field.name.clone(), default.clone());
            } else if !field.optional {
                return Err(e.at.error("field", "missing required field"));
            }
        }
        if !obj.is_empty() {
            return Err(e.at.error("field", "unknown field"));
        }
        if schema.iter().any(|f| f.guard.is_some()) {
            let fields = ordered.iter().map(|(n, v)| (n.as_str(), v)).collect();
            for field in schema {
                if let Some(g) = &field.guard
                    && ordered.contains_key(&field.name)
                    && self.eval(g, &fields, &Frame::new(), d + 1, runtime)? != true
                {
                    return Err(g
                        .at
                        .error("guard", format!("field guard failed for `{}`", field.name)));
                }
            }
        }
        let result = Value::Object(ordered);
        Ok(if let Node::Variant { tag, .. } = &e.node {
            self.meter.charge(tag, e.at)?;
            Value::Object(Map::from_iter([(tag.clone(), result)]))
        } else {
            result
        })
    }
    fn binary(
        &mut self,
        name: &str,
        ty: &Type,
        a: Value,
        b: Value,
        at: Span,
        runtime: bool,
    ) -> Result<Value> {
        match name {
            "and" | "or" if a.is_boolean() && b.is_boolean() => Ok(b),
            "and" | "or" => Err(at.error("type", "expected Boolean operands")),
            "eq" => Ok((a == b).into()),
            "ne" => Ok((a != b).into()),
            "concat" => {
                let (Value::String(mut s), Value::String(t)) = (a, b) else {
                    return Err(at.error("type", "expected strings"));
                };
                s.push_str(&t);
                self.meter.charge(&s, at)?;
                Ok(s.into())
            }
            "lt" | "le" | "gt" | "ge" | "max" | "min" => {
                let ord = self.compare(&a, &b, at)?;
                Ok(match name {
                    "lt" => ord.is_lt().into(),
                    "le" => ord.is_le().into(),
                    "gt" => ord.is_gt().into(),
                    "ge" => ord.is_ge().into(),
                    "min" if ord.is_gt() => b,
                    "max" if ord.is_lt() => b,
                    _ => a,
                })
            }
            _ => arithmetic(name, ty, &a, Some(&b), at, runtime),
        }
    }
    fn compare(&self, a: &Value, b: &Value, at: Span) -> Result<std::cmp::Ordering> {
        let invalid = || at.error("type", "expected ordered operands");
        if let (Some(x), Some(y)) = (num(a), num(b)) {
            return Ok(x.cmp(&y));
        }
        if let (Some(x), Some(y)) = (unsigned(a), unsigned(b)) {
            return Ok(x.cmp(&y));
        }
        if let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) {
            return x.partial_cmp(&y).ok_or_else(invalid);
        }
        if let (Some(x), Some(y)) = (a.as_str(), b.as_str()) {
            return Ok(x.cmp(y));
        }
        let key = |v: &Value| -> Result<usize> {
            let (owner, name) = v
                .as_object()
                .and_then(|o| o.keys().next())
                .and_then(|s| s.rsplit_once('.'))
                .ok_or_else(invalid)?;
            let Some(Shape::Sum {
                options,
                ordered: true,
            }) = self.types.get(owner).map(|t| &t.shape)
            else {
                return Err(invalid());
            };
            options
                .iter()
                .position(|o| o.tag == name)
                .ok_or_else(invalid)
        };
        Ok(key(a)?.cmp(&key(b)?))
    }
    pub fn run(&mut self, e: &Expr) -> Result<Value> {
        self.eval(e, &Frame::new(), &Frame::new(), 0, false)
    }
    fn eval(
        &mut self,
        e: &Expr,
        p: &Frame<'_>,
        locals: &Frame<'_>,
        d: usize,
        runtime: bool,
    ) -> Result<Value> {
        let at = e.at;
        tick(self.meter, d, at)?;
        #[cfg(test)]
        traces::observe(&e.node);
        let mut ev = |x: &Expr| self.eval(x, p, locals, d + 1, runtime);
        let value = match &e.node {
            Node::PendingRange(bounds) => {
                let mut bound = |x: &Expr| {
                    ev(x)?
                        .as_i64()
                        .ok_or_else(|| x.at.error("type", "expected i64 range bound"))
                };
                let start = bound(&bounds[0])?;
                let end = bound(&bounds[1])?;
                materialize(start, end, self.meter, at)
            }
            Node::Fn(f) => {
                self.meter.charge(f, at)?;
                Ok(serde_json::json!({"styio/ir.Fn":f}))
            }
            Node::Lit { value, .. } => {
                self.meter.charge(value, at)?;
                Ok(value.clone())
            }
            Node::Param(n) | Node::Local(n) => {
                let frame = if matches!(e.node, Node::Param(_)) {
                    p
                } else {
                    locals
                };
                let v = frame
                    .get(n.as_str())
                    .ok_or_else(|| at.error("binding", "missing argument"))?;
                self.meter.charge(v, at)?;
                Ok((*v).clone())
            }
            Node::Field { of, name } => ev(of)?
                .as_object_mut()
                .and_then(|o| o.remove(name))
                .ok_or_else(|| at.error("field", "missing field")),
            Node::FieldOr { of, name, fallback } => {
                match ev(of)?.as_object_mut().and_then(|o| o.remove(name)) {
                    Some(v) => Ok(v),
                    None => ev(fallback),
                }
            }
            Node::Record { fields, .. }
            | Node::Variant { fields, .. }
            | Node::Update { fields, .. } => {
                let mut obj = if let Node::Update { of, .. } = &e.node {
                    let Value::Object(o) = ev(of)? else {
                        return Err(at.error("type", "expected a record"));
                    };
                    o
                } else {
                    Map::new()
                };
                for (n, x) in fields {
                    obj.insert(n.clone(), ev(x)?);
                }
                self.construct(e, obj, d, runtime)
            }
            Node::List(items) => {
                let mut out = Vec::new();
                for item in items {
                    match item {
                        Item::Item(x) => out.push(ev(x)?),
                        Item::Spread(x) => {
                            let Value::Array(values) = ev(x)? else {
                                return Err(x.at.error("type", "expected list spread"));
                            };
                            out.extend(values);
                        }
                    }
                }
                Ok(Value::Array(out))
            }
            Node::Tuple(v) => Ok(Value::Array(v.iter().map(ev).collect::<Result<_>>()?)),
            Node::Dict { from, entries } => {
                let mut o = if let Some(base) = from {
                    let Value::Object(o) = ev(base)? else {
                        return Err(base.at.error("type", "expected dictionary spread"));
                    };
                    o
                } else {
                    Map::new()
                };
                // Entries are ordered writes, including values later overwritten.
                for (k, v) in entries {
                    let Value::String(key) = ev(k)? else {
                        return Err(k.at.error("type", "expected string key"));
                    };
                    o.insert(key, ev(v)?);
                }
                o.sort_keys_utf16();
                Ok(Value::Object(o))
            }
            Node::Fmt(parts) => {
                let mut out = String::new();
                for part in parts {
                    match part {
                        Part::Text(s) => out.push_str(s),
                        Part::Expr(x) => match ev(x)? {
                            Value::String(s) => out.push_str(&s),
                            Value::Number(n) => out.push_str(n.as_str()),
                            Value::Bool(b) => out.push_str(if b { "true" } else { "false" }),
                            _ => return Err(x.at.error("type", "expected a printable scalar")),
                        },
                    }
                    if out.len() > crate::MAX_BYTES {
                        return Err(at.error("size", "format string exceeds size limit"));
                    }
                }
                self.meter.charge(&out, at)?;
                Ok(out.into())
            }
            Node::Recover { attempt, fallback } => match ev(attempt) {
                Err(err) if runtime && matches!(err.code.as_str(), "construction" | "guard") => {
                    ev(fallback)
                }
                other => other,
            },
            Node::If { cond, then, other } => match ev(cond)?.as_bool() {
                Some(true) => ev(then),
                Some(false) => ev(other),
                None => Err(cond.at.error("type", "expected Boolean condition")),
            },
            Node::Call { name, member, args } => {
                let values = args.iter().map(ev).collect::<Result<Vec<_>>>()?;
                if let Some(short) = name
                    .strip_prefix("styio/")
                    .filter(|s| scalar::arity(s).is_some())
                {
                    let value = scalar::construct(short, &values, at)?;
                    self.meter.charge(&value, at)?;
                    Ok(value)
                } else {
                    self.named(name, *member, &values, at, d + 1, runtime)
                }
            }
            Node::CallValue { function, args } => {
                let reference = ev(function)?;
                let invalid = || at.error("call", "expected a callable reference");
                if let Some(literal) = reference.get("styio/ir.Fn") {
                    let key = serde_json::to_vec(literal).map_err(|_| invalid())?;
                    let values = args.iter().map(ev).collect::<Result<Vec<_>>>()?;
                    let f = self.literals.get(&key).ok_or_else(invalid)?;
                    return self.call(f, &values, d + 1, runtime);
                }
                let target = reference.get("styio/ir.FnRef").ok_or_else(invalid)?;
                let name = target
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(invalid)?;
                let member = target
                    .get("member")
                    .map(|v| {
                        v.as_u64()
                            .and_then(|n| usize::try_from(n).ok())
                            .ok_or_else(invalid)
                    })
                    .transpose()?;
                let values = args.iter().map(ev).collect::<Result<Vec<_>>>()?;
                self.named(name, member, &values, at, d + 1, runtime)
            }
            Node::Each { over, bind, body } => {
                let values = ev(over)?;
                let mut out = Vec::new();
                let mut visit = |v: &Value| -> Result<()> {
                    let mut frame = locals.clone();
                    if !self.matches_pat(bind, v, &mut frame, d + 1, at)? {
                        return Err(at.error("match", "iteration pattern did not match"));
                    }
                    out.push(self.eval(body, p, &frame, d + 1, runtime)?);
                    Ok(())
                };
                match values {
                    Value::Array(items) => {
                        for v in &items {
                            visit(v)?
                        }
                    }
                    Value::Object(items) => {
                        for (k, v) in items {
                            visit(&Value::Array(vec![k.into(), v]))?
                        }
                    }
                    _ => return Err(at.error("type", "expected iterable collection")),
                }
                Ok(Value::Array(out))
            }
            Node::Match { on, arms } => {
                let values = on.iter().map(ev).collect::<Result<Vec<_>>>()?;
                for a in arms {
                    'alternative: for alt in &a.alts {
                        self.meter.step(at)?;
                        if alt.len() != values.len() {
                            return Err(at.error("match", "pattern arity mismatch"));
                        }
                        let mut frame = locals.clone();
                        for (pat, v) in alt.iter().zip(&values) {
                            if !self.matches_pat(pat, v, &mut frame, d + 1, at)? {
                                continue 'alternative;
                            }
                        }
                        if let Some(g) = &a.guard
                            && self.eval(g, p, &frame, d + 1, runtime)? != true
                        {
                            continue;
                        }
                        return self.eval(&a.body, p, &frame, d + 1, runtime);
                    }
                }
                Err(at.error("match", "no arm matched"))
            }
            Node::Op { name, ty, args } => {
                let (first, second) = match (name.as_str(), args.as_slice()) {
                    ("neg" | "not", [x]) => (x, None),
                    ("neg" | "not", _) => return Err(at.error("operator", "expected one operand")),
                    (_, [x, y]) => (x, Some(y)),
                    _ => return Err(at.error("operator", "expected two operands")),
                };
                let a = ev(first)?;
                match name.as_str() {
                    "not" => {
                        return a
                            .as_bool()
                            .map(|b| Value::Bool(!b))
                            .ok_or_else(|| at.error("type", "expected Boolean"));
                    }
                    "and" if a == false => return Ok(false.into()),
                    "or" if a == true => return Ok(true.into()),
                    "neg" => return arithmetic(name, ty, &a, None, at, runtime),
                    _ => (),
                }
                let b = ev(second.ok_or_else(|| at.error("operator", "missing operand"))?)?;
                self.binary(name, ty, a, b, at, runtime)
            }
        }?;
        if matches!(
            e.node,
            Node::Record { .. }
                | Node::Variant { .. }
                | Node::Each { .. }
                | Node::Update { .. }
                | Node::Tuple(_)
                | Node::List(_)
                | Node::Dict { .. }
        ) {
            check_depth(&value, 0, at, self.meter)?;
        }
        Ok(value)
    }
}
fn materialize(start: i64, end: i64, meter: &mut Meter, at: Span) -> Result<Value> {
    let count = usize::try_from((i128::from(end) - i128::from(start) + 1).max(0))
        .map_err(|_| at.error("budget", "range exceeds evaluation step limit"))?;
    meter.steps(count, at)?;
    meter.reserve_bytes(range_bytes(start, end, count), at)?;
    Ok(Value::Array((start..=end).map(Value::from).collect()))
}

fn range_bytes(start: i64, end: i64, count: usize) -> usize {
    // Count canonical integer digits by decade, without allocating or walking
    // a rejected interval. Negative values also need a minus sign.
    let digits = |mut n: u64| {
        let mut total = 0u128;
        let mut width = 1;
        while n > 0 {
            total += u128::from(n);
            n = n.saturating_sub(9 * width);
            width *= 10;
        }
        total
    };
    let (lo, hi) = (start.min(0).unsigned_abs(), end.min(0).unsigned_abs());
    let bytes = if count == 0 {
        2
    } else {
        1 + count as u128 + digits(end.max(0) as u64)
            - digits(start.saturating_sub(1).max(0) as u64)
            + digits(lo)
            - digits(hi.saturating_sub(1))
            + u128::from(lo - hi.saturating_sub(1))
            + u128::from(start <= 0 && end >= 0)
    };
    usize::try_from(bytes).unwrap_or(usize::MAX)
}

fn check_depth(v: &Value, d: usize, at: Span, meter: &mut Meter) -> Result<()> {
    tick(meter, d, at)?;
    match v {
        Value::Array(a) => a.iter().try_for_each(|v| check_depth(v, d + 1, at, meter)),
        Value::Object(o) => o
            .values()
            .try_for_each(|v| check_depth(v, d + 1, at, meter)),
        _ => Ok(()),
    }
}
impl Eval<'_> {
    fn matches_pat<'a>(
        &mut self,
        pat: &'a Pattern,
        v: &'a Value,
        locals: &mut Frame<'a>,
        d: usize,
        at: Span,
    ) -> Result<bool> {
        tick(self.meter, d, at)?;
        Ok(match pat {
            Pattern::Any {} => true,
            Pattern::Lit(w) => v == w,
            Pattern::Bind(n) | Pattern::Is { bind: n, .. } => {
                if let Pattern::Is { ty, .. } = pat
                    && !self.has_type(ty, v, d, at)?
                {
                    return Ok(false);
                }
                locals.insert(n, v);
                true
            }
            Pattern::List(patterns) | Pattern::Tuple(patterns) => {
                let Some(items) = v.as_array() else {
                    return Ok(false);
                };
                if items.len() != patterns.len() {
                    return Ok(false);
                }
                for (sub, item) in patterns.iter().zip(items) {
                    if !self.matches_pat(sub, item, locals, d + 1, at)? {
                        return Ok(false);
                    }
                }
                true
            }
            Pattern::Tag { fields, .. } | Pattern::Record { fields, .. } => {
                let value = match pat {
                    Pattern::Tag { tag, .. } => v.get(tag),
                    _ => Some(v),
                };
                let Some(obj) = value.and_then(Value::as_object) else {
                    return Ok(false);
                };
                for (name, sub) in fields {
                    let Some(item) = obj.get(name) else {
                        return Ok(false);
                    };
                    if !self.matches_pat(sub, item, locals, d + 1, at)? {
                        return Ok(false);
                    }
                }
                true
            }
        })
    }

    fn has_type(&mut self, t: &Type, v: &Value, d: usize, at: Span) -> Result<bool> {
        tick(self.meter, d, at)?;
        Ok(match t {
            Type::OneOf { one_of } => one_of.contains(v),
            Type::Function { .. } => {
                v.get("styio/ir.FnRef").is_some() || v.get("styio/ir.Fn").is_some()
            }
            Type::List { list } => {
                let Some(items) = v.as_array() else {
                    return Ok(false);
                };
                for item in items {
                    if !self.has_type(list, item, d + 1, at)? {
                        return Ok(false);
                    }
                }
                true
            }
            Type::Tuple { tuple } => {
                let Some(items) = v.as_array() else {
                    return Ok(false);
                };
                if tuple.len() != items.len() {
                    return Ok(false);
                }
                for (ty, item) in tuple.iter().zip(items) {
                    if !self.has_type(ty, item, d + 1, at)? {
                        return Ok(false);
                    }
                }
                true
            }
            Type::Dict { dict } => {
                let Some(obj) = v.as_object() else {
                    return Ok(false);
                };
                for item in obj.values() {
                    if !self.has_type(&dict.value, item, d + 1, at)? {
                        return Ok(false);
                    }
                }
                true
            }
            Type::Name(n) => match n.as_str() {
                "bool" => v.is_boolean(),
                "string" => v.is_string(),
                "f32" | "f64" => v.is_number() && check_number(v, t, at).is_ok(),
                "env_ref" => v.get("styio/resource.Env").is_some(),
                "secret_ref" => v.get("styio/resource.Secret").is_some(),
                _ if integer(t).is_some() => check_number(v, t, at).is_ok(),
                _ if scalar::arity(n).is_some() => scalar::valid(n, v),
                _ => match self.types.get(n).map(|entry| &entry.shape) {
                    Some(Shape::Record { fields }) => {
                        let Some(obj) = v.as_object() else {
                            return Ok(false);
                        };
                        let mut found = 0;
                        for f in fields {
                            self.meter.step(at)?;
                            if let Some(item) = obj.get(&f.name) {
                                if !self.has_type(&f.ty, item, d + 1, at)? {
                                    return Ok(false);
                                }
                                found += 1;
                            } else if !f.optional {
                                return Ok(false);
                            }
                        }
                        obj.len() == found
                    }
                    Some(Shape::Sum { options, .. }) => {
                        for option in options {
                            self.meter.step(at)?;
                            if option.literal.as_ref() == Some(v)
                                || !option.tag.is_empty()
                                    && v.get(format!("{n}.{}", option.tag)).is_some()
                            {
                                return Ok(true);
                            }
                            if let Some(ty) = &option.untagged
                                && self.has_type(ty, v, d + 1, at)?
                            {
                                return Ok(true);
                            }
                        }
                        false
                    }
                    None => false,
                },
            },
        })
    }
}
trait Utf16Order {
    fn sort_keys_utf16(&mut self);
}
impl Utf16Order for Map<String, Value> {
    fn sort_keys_utf16(&mut self) {
        let mut entries: Vec<_> = std::mem::take(self).into_iter().collect();
        entries.sort_unstable_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
        self.extend(entries)
    }
}
