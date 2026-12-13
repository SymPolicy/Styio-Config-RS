//! Validate untrusted IR once and evaluate exported rules with per-request budgets.
use crate::{
    DEPTH, Diagnostic, MAX_BYTES, ORIGIN, Result,
    check::{kind, literal_base, numeric},
    depth,
    eval::{Eval, check_number},
    ir::*,
    scalar,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

mod expression;
mod value;

#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub steps: usize,
    pub depth: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            steps: crate::limits::DEFAULT_STEPS,
            depth: DEPTH,
        }
    }
}

#[derive(Debug)]
pub struct PreparedModule(Module);

fn invalid() -> Diagnostic {
    ORIGIN.error("invalid-ir", "invalid IR shape or type")
}

fn require(condition: bool) -> Result<()> {
    condition.then_some(()).ok_or_else(invalid)
}

fn ident(s: &str) -> bool {
    s.len() <= crate::limits::MAX_IDENT_BYTES
        && s.as_bytes()
            .first()
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn module_id(s: &str) -> bool {
    let mut parts = s.split('/');
    s.len() <= crate::limits::MAX_MODULE_BYTES
        && s.contains('/')
        && crate::valid_package_name(parts.next().unwrap_or_default())
        && parts.all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        })
}

fn literal(v: &Value) -> bool {
    v.is_string() || v.is_i64()
}

fn member<'a>(m: &'a Module, name: &str, index: Option<usize>) -> Result<&'a Callable> {
    let set = m.callables.get(name).ok_or_else(invalid)?;
    require(index.is_some() == (set.len() > 1))?;
    set.get(index.unwrap_or_default()).ok_or_else(invalid)
}

fn signature(f: &Callable, ty: &FunctionType) -> bool {
    f.result == *ty.result && f.params.iter().map(|p| &p.ty).eq(&ty.params)
}

pub fn prepare_bytes(bytes: &[u8]) -> Result<PreparedModule> {
    if bytes.len() > MAX_BYTES {
        return Err(ORIGIN.error("size", "IR exceeds input limit"));
    }
    let module: Module = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if module.canonical_bytes() != bytes {
        return Err(ORIGIN.error("canonical", "expected canonical IR bytes"));
    }
    prepare(module)
}

pub fn validate(module: &Module) -> Result<()> {
    checked(module).map(drop)
}

pub fn prepare(mut module: Module) -> Result<PreparedModule> {
    let checked = checked(&module)?;
    module.types = checked.types;
    module.callables = checked.callables;
    module.literals = checked.literals;
    Ok(PreparedModule(module))
}

impl PreparedModule {
    pub fn module(&self) -> &Module {
        &self.0
    }

    pub fn evaluate(&self, name: &str, args: &[Value], budget: Budget) -> Result<Value> {
        self.dispatch(name, args, None, budget)
    }

    /// Select an exact overload when wire values alone cannot distinguish nominal or integer types.
    pub fn evaluate_typed(&self, name: &str, args: &[ValueEntry], budget: Budget) -> Result<Value> {
        Meter::size(&args, MAX_BYTES, ORIGIN)?;
        let values: Vec<_> = args.iter().map(|v| v.value.clone()).collect();
        self.dispatch(name, &values, Some(args), budget)
    }

    fn dispatch(
        &self,
        name: &str,
        args: &[Value],
        typed: Option<&[ValueEntry]>,
        budget: Budget,
    ) -> Result<Value> {
        let m = &self.0;
        let key = if ident(name) {
            format!("{}.{}", m.module, name)
        } else {
            name.to_owned()
        };
        let set = m
            .callables
            .get(&key)
            .ok_or_else(|| ORIGIN.error("call", "unknown callable"))?;
        if set.iter().all(|f| f.private) {
            return Err(ORIGIN.error("private", "private callable"));
        }
        let mut checker = Checker::new(m, Meter::bounded(budget.steps, budget.depth));
        let mut selected = None;
        let mut mismatch = ORIGIN.error("arguments", "no matching overload");
        for f in set.iter().filter(|f| !f.private) {
            checker.meter.step(ORIGIN)?;
            if typed.is_some_and(|ts| ts.iter().zip(&f.params).any(|(arg, p)| arg.ty != p.ty)) {
                continue;
            }
            if args.len() > f.params.len()
                || f.params[args.len()..].iter().any(|p| p.default.is_none())
            {
                continue;
            }
            let candidate = f
                .params
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let arg = args.get(i).or(p.default.as_ref()).ok_or_else(invalid)?;
                    checker.value(arg, &p.ty, 0, i < args.len())
                })
                .collect::<Result<Vec<_>>>();
            match candidate {
                Ok(values) => {
                    if selected.is_some() {
                        return Err(ORIGIN.error("overload", "ambiguous overload"));
                    }
                    selected = Some((f, values, std::mem::take(&mut checker.guards)));
                }
                Err(e)
                    if matches!(
                        e.code.as_str(),
                        "invalid-ir" | "integer-range" | "float-range" | "type"
                    ) =>
                {
                    mismatch = e;
                    checker.guards.clear();
                }
                Err(e) => return Err(e),
            }
        }
        let (f, values, guards) = selected.ok_or(mismatch)?;
        checker.meter.charge(&values, ORIGIN)?;
        let mut eval = Eval {
            literals: &m.literals,
            calls: &m.callables,
            types: &m.types,
            meter: &mut checker.meter,
        };
        for guard in guards {
            eval.run(&guard)?;
        }
        let result = eval.invoke(f, &values)?;
        Meter::size(&result, MAX_BYTES, ORIGIN)?;
        Ok(result)
    }

    /// Pass a Serde tuple or sequence of positional arguments.
    pub fn evaluate_serde<T: DeserializeOwned>(
        &self,
        name: &str,
        args: impl Serialize,
        budget: Budget,
    ) -> Result<T> {
        let args = serde_json::to_value(args)
            .map_err(|_| ORIGIN.error("arguments", "could not encode arguments"))?;
        let args = args
            .as_array()
            .ok_or_else(|| ORIGIN.error("arguments", "expected positional arguments"))?;
        serde_json::from_value(self.evaluate(name, args, budget)?)
            .map_err(|_| ORIGIN.error("result", "result type mismatch"))
    }
}

type Scope = BTreeMap<String, Type>;
type Graph = BTreeMap<String, BTreeSet<String>>;

fn acyclic(graph: &Graph) -> Result<()> {
    fn visit<'a>(
        graph: &'a Graph,
        name: &'a str,
        path: &mut BTreeSet<&'a str>,
        done: &mut BTreeSet<&'a str>,
    ) -> Result<()> {
        if done.contains(name) {
            return Ok(());
        }
        depth(path.len(), ORIGIN)?;
        if !path.insert(name) {
            return Err(ORIGIN.error("cycle", "recursive dependency"));
        }
        if let Some(edges) = graph.get(name) {
            for next in edges {
                visit(graph, next, path, done)?;
            }
        }
        path.remove(name);
        done.insert(name);
        Ok(())
    }
    let mut done = BTreeSet::new();
    for key in graph.keys() {
        visit(graph, key, &mut BTreeSet::new(), &mut done)?;
    }
    Ok(())
}

struct Checker<'a> {
    literals: BTreeMap<Vec<u8>, Callable>,
    m: &'a Module,
    meter: Meter,
    guards: Vec<Expr>,
    deps: BTreeSet<String>,
    params: Scope,
}

impl<'a> Checker<'a> {
    fn new(m: &'a Module, meter: Meter) -> Self {
        Self {
            literals: BTreeMap::new(),
            m,
            meter,
            guards: Vec::new(),
            deps: BTreeSet::new(),
            params: Scope::new(),
        }
    }

    fn ty(&self, t: &Type, d: usize) -> Result<()> {
        depth(d, ORIGIN)?;
        match t {
            Type::Name(n) => require(
                matches!(n.as_str(), "bool" | "string" | "env_ref" | "secret_ref")
                    || numeric(t)
                    || scalar::arity(n).is_some()
                    || self.m.types.contains_key(n),
            ),
            Type::List { list } => self.ty(list, d + 1),
            Type::Dict { dict } => {
                require(*dict.key == Type::name("string"))?;
                self.ty(&dict.value, d + 1)
            }
            Type::Tuple { tuple } => {
                require(tuple.len() >= 2)?;
                tuple.iter().try_for_each(|t| self.ty(t, d + 1))
            }
            Type::OneOf { one_of } => {
                let mut seen = std::collections::HashSet::new();
                let strings = one_of.first().ok_or_else(invalid)?.is_string();
                require(
                    one_of
                        .iter()
                        .all(|v| literal(v) && v.is_string() == strings && seen.insert(v)),
                )
            }
            Type::Function { function } => function
                .params
                .iter()
                .chain([function.result.as_ref()])
                .try_for_each(|t| self.ty(t, d + 1)),
        }
    }

    fn fields(
        &mut self,
        fs: &mut [Field],
        params: bool,
        edges: &mut BTreeSet<String>,
    ) -> Result<Scope> {
        let mut scope = Scope::new();
        let mut defaulted = false;
        for f in &*fs {
            require(ident(&f.name) && !scope.contains_key(&f.name))?;
            self.ty(&f.ty, 0)?;
            if params {
                require(
                    !f.optional
                        && f.guard.is_none()
                        && f.doc.is_none()
                        && (!defaulted || f.default.is_some()),
                )?;
                defaulted = f.default.is_some();
            } else if !f.optional {
                direct(&f.ty, edges);
            } else {
                require(f.default.is_none())?;
            }
            scope.insert(f.name.clone(), f.ty.clone());
            if let Some(v) = &f.default {
                self.value(v, &f.ty, 0, false)?;
            }
        }
        for f in &*fs {
            if f.optional {
                scope.remove(&f.name);
            }
        }
        if fs.iter().any(|f| f.guard.is_some()) {
            std::mem::swap(&mut self.params, &mut scope);
            let result = fs
                .iter_mut()
                .filter_map(|f| f.guard.as_mut())
                .try_for_each(|g| {
                    self.expr(g, &Scope::new(), Some(&Type::name("bool")), 0)
                        .map(drop)
                });
            std::mem::swap(&mut self.params, &mut scope);
            result?;
        }
        Ok(scope)
    }
}

fn direct(t: &Type, edges: &mut BTreeSet<String>) {
    match t {
        Type::Name(q) if q.contains('.') => {
            edges.insert(q.clone());
        }
        Type::Tuple { tuple } => {
            for t in tuple {
                direct(t, edges);
            }
        }
        _ => {}
    }
}

struct Checked {
    literals: BTreeMap<Vec<u8>, Callable>,
    types: BTreeMap<String, TypeEntry>,
    callables: BTreeMap<String, Vec<Callable>>,
}

fn checked(module: &Module) -> Result<Checked> {
    require(module.styio_ir == 1 && module.edition == "2026" && module_id(&module.module))?;
    Meter::size(module, MAX_BYTES, ORIGIN)?;
    let mut names = BTreeSet::new();
    for n in module
        .types
        .keys()
        .chain(module.values.keys())
        .chain(module.callables.keys())
    {
        let (id, name) = n.rsplit_once('.').ok_or_else(invalid)?;
        require(ident(name) && module_id(id) && names.insert(n))?;
        if id != module.module {
            require(id.split('/').next() == module.module.split('/').next())?;
            require(
                module.types.contains_key(n)
                    || module
                        .callables
                        .get(n)
                        .is_some_and(|set| set.iter().all(|f| f.private)),
            )?;
        }
    }
    // Keep declarations immutable for forward lookups while annotating update nodes.
    let mut out = Checked {
        literals: BTreeMap::new(),
        types: module.types.clone(),
        callables: module.callables.clone(),
    };
    let mut c = Checker::new(module, Meter::default());
    let mut shapes = Graph::new();
    let mut calls = Graph::new();
    for (n, entry) in &mut out.types {
        let edges = shapes.entry(n.clone()).or_default();
        match &mut entry.shape {
            Shape::Record { fields } => {
                require(!fields.is_empty())?;
                c.fields(fields, false, edges)?;
            }
            Shape::Sum { options, ordered } => {
                require(
                    !options.is_empty()
                        && *ordered
                            == options
                                .iter()
                                .all(|o| !o.tag.is_empty() && o.fields.is_empty()),
                )?;
                let mut tags = BTreeSet::new();
                let mut literals = std::collections::HashSet::new();
                let mut bare = BTreeSet::new();
                let mut base = None;
                for o in options {
                    match (&o.literal, &o.untagged, o.tag.is_empty()) {
                        (None, None, false) => {
                            require(ident(&o.tag) && tags.insert(&o.tag))?;
                            c.fields(&mut o.fields, false, edges)?;
                        }
                        (Some(l), None, true) => {
                            let k = if l.is_string() { "string" } else { "number" };
                            require(
                                o.fields.is_empty()
                                    && literal(l)
                                    && literals.insert(l)
                                    && !bare.contains(k)
                                    && base.is_none_or(|b| b == k),
                            )?;
                            base = Some(k);
                        }
                        (None, Some(t), true) => {
                            c.ty(t, 0)?;
                            require(
                                o.fields.is_empty()
                                    && base != Some(kind(t))
                                    && bare.insert(kind(t)),
                            )?;
                            direct(t, edges);
                        }
                        _ => return Err(invalid()),
                    }
                }
            }
        }
        calls.insert(n.clone(), std::mem::take(&mut c.deps));
    }
    acyclic(&shapes)?;
    for (name, set) in &mut out.callables {
        require(!set.is_empty())?;
        require(set.iter().all(|f| f.private == set[0].private))?;
        let mut signatures: Vec<&[Field]> = Vec::new();
        for (i, f) in set.iter_mut().enumerate() {
            c.params = c.fields(&mut f.params, true, &mut BTreeSet::new())?;
            let required = |fs: &[Field]| fs.iter().take_while(|p| p.default.is_none()).count();
            for previous in &signatures {
                c.meter.step(ORIGIN)?;
                let common = required(previous).max(required(&f.params));
                if common <= previous.len().min(f.params.len())
                    && previous
                        .iter()
                        .zip(&f.params)
                        .take(common)
                        .all(|(a, b)| a.ty == b.ty)
                {
                    return Err(ORIGIN.error("overload", "indistinguishable signatures"));
                }
            }
            signatures.push(&f.params);
            c.ty(&f.result, 0)?;
            c.expr(&mut f.body, &Scope::new(), Some(&f.result), 0)?;
            calls.insert(format!("{name}:{i}"), std::mem::take(&mut c.deps));
        }
    }
    acyclic(&calls)?;
    for v in module.values.values() {
        c.ty(&v.ty, 0)?;
        c.value(&v.value, &v.ty, 0, false)?;
    }
    out.literals = c.literals;
    let mut eval = Eval {
        literals: &out.literals,
        calls: &out.callables,
        types: &out.types,
        meter: &mut c.meter,
    };
    for guard in c.guards {
        eval.run(&guard)?;
    }
    Ok(out)
}
