use super::*;
use serde_json::Map;

fn resource(name: &str, v: &Value) -> bool {
    let key = if name == "env_ref" {
        "styio/resource.Env"
    } else {
        "styio/resource.Secret"
    };
    if v.as_object().map(Map::len) != Some(1) || v[key].as_object().map(Map::len) != Some(1) {
        return false;
    }
    let Some(s) = v[key]["name"].as_str() else {
        return false;
    };
    if name == "env_ref" {
        s.as_bytes()
            .first()
            .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
            && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    } else {
        let start = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
        s.len() <= crate::limits::MAX_SECRET_REF_BYTES
            && s.bytes().next().is_some_and(start)
            && s.bytes().all(|c| start(c) || b"._/-".contains(&c))
    }
}

fn scalar_order(name: &str, v: &Value) -> bool {
    let keys: &[&str] = match name {
        "duration" | "timestamp" => &["seconds", "nanos"],
        "url" => &["scheme", "host", "port", "path", "query", "fragment"],
        "time_window"
            if scalar_order("duration", &v["start"]) && scalar_order("duration", &v["end"]) =>
        {
            &["zone", "start", "end"]
        }
        "time_window" => return false,
        _ => return true,
    };
    v.as_object().is_some_and(|o| {
        o.keys()
            .map(String::as_str)
            .eq(keys.iter().copied().filter(|k| o.contains_key(*k)))
    })
}

impl Checker<'_> {
    pub(super) fn value(&mut self, v: &Value, t: &Type, d: usize, host: bool) -> Result<Value> {
        if d > self.meter.depth {
            return Err(ORIGIN.error("depth", "value nesting limit exceeded"));
        }
        self.meter.step(ORIGIN)?;
        match t {
            Type::Name(_) if numeric(t) => {
                require(v.is_number())?;
                let checked = check_number(v, t, ORIGIN)?;
                require(host || checked == *v)?;
                return Ok(checked);
            }
            Type::Name(n) if n == "bool" => require(v.is_boolean())?,
            Type::Name(n) if n == "string" => require(v.is_string())?,
            Type::Name(n) if matches!(n.as_str(), "env_ref" | "secret_ref") => {
                require(resource(n, v))?
            }
            Type::Name(n) if scalar::arity(n).is_some() => {
                require(scalar::valid(n, v) && (host || scalar_order(n, v)))?
            }
            Type::Name(n) => {
                let shape = &self.m.types.get(n).ok_or_else(invalid)?.shape;
                match shape {
                    Shape::Record { fields } => return self.object(v, n, fields, d, host),
                    Shape::Sum { options, .. } => {
                        let mut result = None;
                        for o in options {
                            self.meter.step(ORIGIN)?;
                            let matched = if let Some(ty) = &o.untagged {
                                let checkpoint = self.guards.len();
                                match self.value(v, ty, d + 1, host) {
                                    Ok(value) => Some(value),
                                    Err(e)
                                        if !matches!(
                                            e.code.as_str(),
                                            "budget" | "depth" | "size"
                                        ) =>
                                    {
                                        self.guards.truncate(checkpoint);
                                        None
                                    }
                                    Err(e) => return Err(e),
                                }
                            } else if o.literal.as_ref() == Some(v) {
                                Some(v.clone())
                            } else if !o.tag.is_empty()
                                && v.as_object().is_some_and(|o| o.len() == 1)
                            {
                                let tag = format!("{n}.{}", o.tag);
                                if let Some(payload) = v.get(&tag) {
                                    let obj = self.object(payload, &tag, &o.fields, d + 1, host)?;
                                    Some(Value::Object(Map::from_iter([(tag, obj)])))
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            if let Some(value) = matched {
                                require(result.is_none())?;
                                result = Some(value);
                            }
                        }
                        return result.ok_or_else(invalid);
                    }
                }
            }
            Type::OneOf { one_of } => require(one_of.contains(v))?,
            Type::List { list } => {
                return v
                    .as_array()
                    .ok_or_else(invalid)?
                    .iter()
                    .map(|item| self.value(item, list, d + 1, host))
                    .collect::<Result<Vec<_>>>()
                    .map(Value::Array);
            }
            Type::Tuple { tuple } => {
                let xs = v.as_array().ok_or_else(invalid)?;
                require(xs.len() == tuple.len())?;
                return xs
                    .iter()
                    .zip(tuple)
                    .map(|(item, t)| self.value(item, t, d + 1, host))
                    .collect::<Result<Vec<_>>>()
                    .map(Value::Array);
            }
            Type::Dict { dict } => {
                let obj = v.as_object().ok_or_else(invalid)?;
                let mut keys: Vec<_> = obj.keys().collect();
                let order = |a: &&String, b: &&String| a.encode_utf16().cmp(b.encode_utf16());
                if host {
                    keys.sort_unstable_by(order);
                } else {
                    require(keys.is_sorted_by(|a, b| order(a, b).is_lt()))?;
                }
                return keys
                    .into_iter()
                    .map(|k| Ok((k.clone(), self.value(&obj[k], &dict.value, d + 1, host)?)))
                    .collect::<Result<Map<_, _>>>()
                    .map(Value::Object);
            }
            Type::Function { function } => {
                let obj = v.as_object().ok_or_else(invalid)?;
                if let Some(raw) = obj.get("styio/ir.Fn") {
                    require(!host && obj.len() == 1)?;
                    let mut f: Callable =
                        serde_json::from_value(raw.clone()).map_err(|_| invalid())?;
                    require(
                        signature(&f, function)
                            && serde_json::to_vec(&f).map_err(|_| invalid())?
                                == serde_json::to_vec(raw).map_err(|_| invalid())?,
                    )?;
                    self.literal_function(&mut f, d + 1)?;
                    return Ok(v.clone());
                }
                let r = v["styio/ir.FnRef"].as_object().ok_or_else(invalid)?;
                require(
                    obj.len() == 1
                        && r.len() == 1 + usize::from(r.contains_key("member"))
                        && (host || r.keys().next().is_some_and(|k| k == "name")),
                )?;
                let name = r.get("name").and_then(Value::as_str).ok_or_else(invalid)?;
                let idx = r
                    .get("member")
                    .map(|v| {
                        v.as_u64()
                            .and_then(|n| usize::try_from(n).ok())
                            .ok_or_else(invalid)
                    })
                    .transpose()?;
                let f = member(self.m, name, idx)?;
                require(signature(f, function) && (!host || !f.private))?;
            }
        }
        Ok(v.clone())
    }

    fn object(
        &mut self,
        v: &Value,
        owner: &str,
        fields: &[Field],
        d: usize,
        host: bool,
    ) -> Result<Value> {
        let obj = v.as_object().ok_or_else(invalid)?;
        let mut out = Map::new();
        for f in fields {
            self.meter.step(ORIGIN)?;
            if let Some(x) = obj.get(&f.name) {
                out.insert(f.name.clone(), self.value(x, &f.ty, d + 1, host)?);
            } else {
                require(f.optional)?;
            }
        }
        require(obj.len() == out.len() && (host || obj.keys().eq(out.keys())))?;
        if fields
            .iter()
            .any(|f| f.guard.is_some() && out.contains_key(&f.name))
        {
            // Replay construction only after every guard and reachable body is checked.
            self.meter.charge(&out, ORIGIN)?;
            let mut literals = Fields::new();
            for f in fields {
                if let Some(value) = out.get(&f.name) {
                    self.meter.charge(&f.ty, ORIGIN)?;
                    literals.insert(
                        f.name.clone(),
                        Expr {
                            node: Node::Lit {
                                ty: f.ty.clone(),
                                value: value.clone(),
                            },
                            at: ORIGIN,
                        },
                    );
                }
            }
            let node = if self.m.types.contains_key(owner) {
                Node::Record {
                    ty: Type::name(owner),
                    fields: literals,
                }
            } else {
                Node::Variant {
                    tag: owner.into(),
                    fields: literals,
                }
            };
            self.guards.push(Expr { node, at: ORIGIN });
        }
        Ok(Value::Object(out))
    }
}
