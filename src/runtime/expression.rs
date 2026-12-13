use super::*;

fn record<'a>(m: &'a Module, t: &Type) -> Result<&'a [Field]> {
    if let Type::Name(n) = t
        && let Some(Shape::Record { fields }) = m.types.get(n).map(|e| &e.shape)
    {
        return Ok(fields);
    }
    Err(invalid())
}

fn variant<'a>(m: &'a Module, tag: &str) -> Result<&'a [Field]> {
    let (owner, name) = tag.rsplit_once('.').ok_or_else(invalid)?;
    require(ident(name))?;
    let Some(Shape::Sum { options, .. }) = m.types.get(owner).map(|e| &e.shape) else {
        return Err(invalid());
    };
    Ok(&options
        .iter()
        .find(|o| o.tag == name)
        .ok_or_else(invalid)?
        .fields)
}

fn bind(scope: &mut Scope, name: &str, t: &Type) -> Result<()> {
    require(ident(name) && scope.insert(name.into(), t.clone()).is_none())
}

fn frozen(e: &Expr) -> Option<&Value> {
    match &e.node {
        Node::Lit { value, .. } => Some(value),
        Node::Field { of, name } => frozen(of)?.get(name),
        _ => None,
    }
}

impl Checker<'_> {
    pub(super) fn literal_function(&mut self, f: &mut Callable, d: usize) -> Result<Type> {
        depth(d, ORIGIN)?;
        require(!f.private && f.doc.is_none() && f.params.iter().all(|p| p.default.is_none()))?;
        let params = self.fields(&mut f.params, true, &mut BTreeSet::new())?;
        let old = std::mem::replace(&mut self.params, params);
        self.ty(&f.result, 0)?;
        self.expr(&mut f.body, &Scope::new(), Some(&f.result), d + 1)?;
        self.params = old;
        self.meter.charge(f, ORIGIN)?;
        self.literals
            .insert(serde_json::to_vec(f).map_err(|_| invalid())?, f.clone());
        Ok(Type::Function {
            function: FunctionType {
                params: f.params.iter().map(|p| p.ty.clone()).collect(),
                result: Box::new(f.result.clone()),
            },
        })
    }
    pub(super) fn expr(
        &mut self,
        e: &mut Expr,
        scope: &Scope,
        want: Option<&Type>,
        d: usize,
    ) -> Result<Type> {
        depth(d, ORIGIN)?;
        if e.at.line == 0 {
            e.at = ORIGIN;
        }
        self.meter.step(ORIGIN)?;
        let next = d + 1;
        let actual = match &mut e.node {
            Node::PendingRange(_) => return Err(invalid()),
            Node::Fn(f) => self.literal_function(f, next)?,
            Node::Lit { ty, value } => {
                self.ty(ty, 0)?;
                self.value(value, ty, 0, false)?;
                ty.clone()
            }
            Node::Param(n) => self.params.get(n).ok_or_else(invalid)?.clone(),
            Node::Local(n) => scope.get(n).ok_or_else(invalid)?.clone(),
            Node::Field { of, name } => self.field(of, name, None, scope, next)?,
            Node::FieldOr { of, name, fallback } => {
                self.field(of, name, Some(fallback), scope, next)?
            }
            Node::Record { ty, fields } => {
                let Type::Name(owner) = ty else {
                    return Err(invalid());
                };
                self.deps.insert(owner.clone());
                self.construct(record(self.m, ty)?, fields, false, scope, next)?;
                ty.clone()
            }
            Node::Variant { tag, fields } => {
                let fs = variant(self.m, tag)?;
                let (owner, _) = tag.rsplit_once('.').ok_or_else(invalid)?;
                self.deps.insert(owner.into());
                self.construct(fs, fields, false, scope, next)?;
                Type::name(owner)
            }
            Node::Update { of, fields, owner } => {
                let t = self.expr(of, scope, None, next)?;
                let Type::Name(name) = &t else {
                    return Err(invalid());
                };
                owner.clone_from(name);
                self.deps.insert(name.clone());
                self.construct(record(self.m, &t)?, fields, true, scope, next)?;
                t
            }
            Node::List(items) => {
                let mut elem = match want {
                    Some(Type::List { list }) => Some((**list).clone()),
                    _ => None,
                };
                for item in items {
                    elem = Some(match item {
                        Item::Item(x) => self.expr(x, scope, elem.as_ref(), next)?,
                        Item::Spread(x) => {
                            let expected = elem.clone().map(Type::list);
                            let Type::List { list } =
                                self.expr(x, scope, expected.as_ref(), next)?
                            else {
                                return Err(invalid());
                            };
                            *list
                        }
                    });
                }
                Type::list(elem.ok_or_else(invalid)?)
            }
            Node::Tuple(items) => {
                require(items.len() >= 2)?;
                let expected = match want {
                    Some(Type::Tuple { tuple }) => tuple.as_slice(),
                    _ => &[],
                };
                Type::Tuple {
                    tuple: items
                        .iter_mut()
                        .enumerate()
                        .map(|(i, e)| self.expr(e, scope, expected.get(i), next))
                        .collect::<Result<_>>()?,
                }
            }
            Node::Dict { from, entries } => {
                let mut elem = match want {
                    Some(Type::Dict { dict }) => Some((*dict.value).clone()),
                    _ => None,
                };
                if let Some(e) = from {
                    let Type::Dict { dict } = self.expr(e, scope, want, next)? else {
                        return Err(invalid());
                    };
                    elem = Some(*dict.value);
                }
                for (k, v) in entries {
                    self.expr(k, scope, Some(&Type::name("string")), next)?;
                    elem = Some(self.expr(v, scope, elem.as_ref(), next)?);
                }
                Type::dict(elem.ok_or_else(invalid)?)
            }
            Node::Fmt(parts) => {
                for p in parts {
                    if let Part::Expr(x) = p {
                        let t = self.expr(x, scope, None, next)?;
                        let t = literal_base(self.m, &t, &mut self.meter, ORIGIN)?.unwrap_or(t);
                        require(
                            numeric(&t) || matches!(&t,Type::Name(n) if n=="bool"||n=="string"),
                        )?;
                    }
                }
                Type::name("string")
            }
            Node::Op { name, ty, args } => self.op(name, ty, args, scope, next)?,
            Node::If { cond, then, other } => {
                self.expr(cond, scope, Some(&Type::name("bool")), next)?;
                let t = self.expr(then, scope, want, next)?;
                self.expr(other, scope, Some(&t), next)?
            }
            Node::Recover { attempt, fallback } => {
                let t = self.expr(attempt, scope, want, next)?;
                self.expr(fallback, scope, Some(&t), next)?
            }
            Node::Call {
                name,
                member: index,
                args,
            } => {
                if let Some(short) = name.strip_prefix("styio/").filter(|s| !s.contains('.')) {
                    if scalar::arity(short) != Some(args.len()) || index.is_some() {
                        return Err(ORIGIN.error("effect", "unknown or invalid library call"));
                    }
                    for e in &mut *args {
                        self.expr(e, scope, Some(&Type::name("string")), next)?;
                    }
                    if let Some(values) = args
                        .iter()
                        .map(|e| match &e.node {
                            Node::Lit { value, .. } => Some(value.clone()),
                            _ => None,
                        })
                        .collect::<Option<Vec<_>>>()
                    {
                        scalar::construct(short, &values, e.at)?;
                    }
                    Type::name(short)
                } else {
                    let f = member(self.m, name, *index)?;
                    self.deps
                        .insert(format!("{name}:{}", index.unwrap_or_default()));
                    require(args.len() == f.params.len())?;
                    for (e, p) in args.iter_mut().zip(&f.params) {
                        self.expr(e, scope, Some(&p.ty), next)?;
                    }
                    f.result.clone()
                }
            }
            Node::CallValue { function, args } => {
                let Type::Function { function: ty } = self.expr(function, scope, None, next)?
                else {
                    return Err(invalid());
                };
                require(args.len() == ty.params.len())?;
                for (arg, p) in args.iter_mut().zip(&ty.params) {
                    self.expr(arg, scope, Some(p), next)?;
                }
                if let Some(value) = frozen(function) {
                    if let Some(target) = value.get("styio/ir.FnRef") {
                        let name = target["name"].as_str().ok_or_else(invalid)?;
                        let i = target["member"].as_u64().unwrap_or_default();
                        self.deps.insert(format!("{name}:{i}"));
                    }
                } else if !matches!(function.node, Node::Fn(_)) {
                    // A dynamic call may reach any function with this signature.
                    for (name, set) in &self.m.callables {
                        for (i, f) in set.iter().enumerate() {
                            self.meter.step(ORIGIN)?;
                            if signature(f, &ty) {
                                self.deps.insert(format!("{name}:{i}"));
                            }
                        }
                    }
                }
                *ty.result
            }
            Node::Each { over, bind, body } => {
                let item = match self.expr(over, scope, None, next)? {
                    Type::List { list } => *list,
                    Type::Dict { dict } => Type::Tuple {
                        tuple: vec![*dict.key, *dict.value],
                    },
                    _ => return Err(invalid()),
                };
                let mut bound = Scope::new();
                self.pattern(bind, &item, &mut bound, next)?;
                let mut inner = scope.clone();
                inner.extend(bound);
                let expected = match want {
                    Some(Type::List { list }) => Some(list.as_ref()),
                    _ => None,
                };
                Type::list(self.expr(body, &inner, expected, next)?)
            }
            Node::Match { on, arms } => self.match_expr(on, arms, scope, want, next)?,
        };
        actual.check_depth(0, ORIGIN)?;
        self.meter.charge(&actual, ORIGIN)?;
        if let Some(expected) = want
            && *expected != actual
        {
            if literal_base(self.m, &actual, &mut self.meter, ORIGIN)?.as_ref() == Some(expected) {
                return Ok(expected.clone());
            }
            if let Type::Name(n) = expected
                && let Some(Shape::Sum { options, .. }) = self.m.types.get(n).map(|t| &t.shape)
                && options.iter().any(|o| o.untagged.as_ref() == Some(&actual))
            {
                return Ok(expected.clone());
            }
            return Err(invalid());
        }
        Ok(actual)
    }

    fn construct(
        &mut self,
        fs: &[Field],
        fields: &mut Fields<Expr>,
        update: bool,
        scope: &Scope,
        d: usize,
    ) -> Result<()> {
        let mut provided = fields.iter_mut().peekable();
        for f in fs {
            self.meter.step(ORIGIN)?;
            if provided.peek().is_some_and(|(name, _)| **name == f.name) {
                let (_, e) = provided.next().ok_or_else(invalid)?;
                self.expr(e, scope, Some(&f.ty), d)?;
            } else {
                require(update || f.optional)?;
            }
        }
        require(provided.next().is_none())
    }

    fn field(
        &mut self,
        of: &mut Expr,
        name: &str,
        fallback: Option<&mut Expr>,
        scope: &Scope,
        d: usize,
    ) -> Result<Type> {
        let t = self.expr(of, scope, None, d)?;
        let Type::Name(n) = &t else {
            return Err(invalid());
        };
        let (ty, optional) = if let Some(t) = scalar::field(n, name) {
            (t, n == "url" && matches!(name, "query" | "fragment"))
        } else {
            let f = record(self.m, &t)?
                .iter()
                .find(|f| f.name == name)
                .ok_or_else(invalid)?;
            (f.ty.clone(), f.optional)
        };
        require(optional == fallback.is_some())?;
        if let Some(e) = fallback {
            self.expr(e, scope, Some(&ty), d)?;
        }
        Ok(ty)
    }

    fn op(
        &mut self,
        name: &str,
        ty: &Type,
        args: &mut [Expr],
        scope: &Scope,
        d: usize,
    ) -> Result<Type> {
        self.ty(ty, 0)?;
        require(args.len() == if matches!(name, "neg" | "not") { 1 } else { 2 })?;
        let first = self.expr(&mut args[0], scope, None, d)?;
        let first = literal_base(self.m, &first, &mut self.meter, ORIGIN)?.unwrap_or(first);
        if let Some(arg) = args.get_mut(1) {
            self.expr(arg, scope, Some(&first), d)?;
        }
        let ordered = numeric(&first)
            || matches!(&first,Type::Name(n) if n=="string"||matches!(self.m.types.get(n).map(|t|&t.shape),Some(Shape::Sum{ordered:true,..})));
        let target = match name {
            "and" | "or" | "not" if first == Type::name("bool") => first,
            "concat" if first == Type::name("string") => first,
            "add" | "sub" | "mul" | "div" | "rem" | "neg" if numeric(&first) => first,
            "eq" | "ne" if ordered || first == Type::name("bool") => Type::name("bool"),
            "lt" | "le" | "gt" | "ge" if ordered => Type::name("bool"),
            "max" | "min" if ordered => first,
            _ => return Err(ORIGIN.error("operator", "unsupported operator or operands")),
        };
        require(*ty == target)?;
        Ok(target)
    }

    fn match_expr(
        &mut self,
        on: &mut [Expr],
        arms: &mut [Arm],
        scope: &Scope,
        want: Option<&Type>,
        d: usize,
    ) -> Result<Type> {
        require(!on.is_empty())?;
        let types = on
            .iter_mut()
            .map(|e| self.expr(e, scope, None, d))
            .collect::<Result<Vec<_>>>()?;
        let mut result = None;
        for arm in &mut *arms {
            let mut names = None;
            for alt in &arm.alts {
                require(alt.len() == types.len())?;
                let mut bound = Scope::new();
                for (p, t) in alt.iter().zip(&types) {
                    self.pattern(p, t, &mut bound, d)?;
                }
                require(names.as_ref().is_none_or(|prev| *prev == bound))?;
                names = Some(bound);
            }
            let mut inner = scope.clone();
            inner.extend(names.ok_or_else(invalid)?);
            if let Some(e) = &mut arm.guard {
                self.expr(e, &inner, Some(&Type::name("bool")), d)?;
            }
            result = Some(self.expr(&mut arm.body, &inner, result.as_ref().or(want), d)?);
        }
        crate::coverage::check(&self.m.types, &types, arms, ORIGIN, &mut self.meter)?;
        result.ok_or_else(invalid)
    }

    fn pattern(&mut self, pat: &Pattern, t: &Type, bound: &mut Scope, d: usize) -> Result<()> {
        depth(d, ORIGIN)?;
        self.meter.step(ORIGIN)?;
        match pat {
            Pattern::Any {} => Ok(()),
            Pattern::Bind(n) => bind(bound, n, t),
            Pattern::Lit(v) => {
                require(v.is_string() || v.is_number() || v.is_boolean())?;
                if let Type::Name(q) = t
                    && let Some(Shape::Sum { options, .. }) = self.m.types.get(q).map(|e| &e.shape)
                {
                    require(options.iter().any(|o| o.literal.as_ref() == Some(v)))?;
                }
                self.value(v, t, 0, false)?;
                Ok(())
            }
            Pattern::Is { ty, bind: n } => {
                let Type::Name(q) = t else {
                    return Err(invalid());
                };
                let Some(Shape::Sum { options, .. }) = self.m.types.get(q).map(|e| &e.shape) else {
                    return Err(invalid());
                };
                require(options.iter().any(|o| o.untagged.as_ref() == Some(ty)))?;
                bind(bound, n, ty)
            }
            Pattern::List(ps) => {
                let Type::List { list } = t else {
                    return Err(invalid());
                };
                ps.iter()
                    .try_for_each(|p| self.pattern(p, list, bound, d + 1))
            }
            Pattern::Tuple(ps) => {
                let Type::Tuple { tuple } = t else {
                    return Err(invalid());
                };
                require(ps.len() == tuple.len())?;
                ps.iter()
                    .zip(tuple)
                    .try_for_each(|(p, t)| self.pattern(p, t, bound, d + 1))
            }
            Pattern::Record { fields, rest } | Pattern::Tag { fields, rest, .. } => {
                let fs = if let Pattern::Tag { tag, .. } = pat {
                    let (name, _) = tag.rsplit_once('.').ok_or_else(invalid)?;
                    require(*t == Type::name(name))?;
                    variant(self.m, tag)?
                } else {
                    record(self.m, t)?
                };
                let mut count = 0;
                for f in fs {
                    self.meter.step(ORIGIN)?;
                    if let Some(p) = fields.get(&f.name) {
                        require(!f.optional && fields.get_index_of(&f.name) == Some(count))?;
                        self.pattern(p, &f.ty, bound, d + 1)?;
                        count += 1;
                    } else {
                        require(*rest)?;
                    }
                }
                require(count == fields.len())
            }
        }
    }
}
