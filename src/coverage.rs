use crate::{Result, Span, depth, ir::*};
use std::collections::{BTreeMap, BTreeSet};

type Types = BTreeMap<String, TypeEntry>;
type Row<'a> = Vec<Option<&'a Pattern>>;

pub(crate) fn check(
    types: &Types,
    on: &[Type],
    arms: &[Arm],
    at: Span,
    meter: &mut Meter,
) -> Result<()> {
    let rows = arms
        .iter()
        .enumerate()
        .flat_map(|(i, a)| a.alts.iter().map(move |ps| (i, ps)))
        .collect::<Vec<_>>();
    if rows.is_empty() || on.is_empty() || rows.iter().any(|(_, ps)| ps.len() != on.len()) {
        return Err(at.error("match", "invalid pattern arity"));
    }
    let mut seen = vec![false; arms.len()];
    let mut c = Coverage { types, meter, at };
    let mut cases = vec![vec![true; rows.len()]];
    for (i, t) in on.iter().enumerate() {
        let pats = rows.iter().map(|(_, ps)| Some(&ps[i])).collect();
        let column = c.domain(t, &pats, 0)?;
        cases = c.product(&cases, &column)?;
    }
    for case in cases {
        let mut covered = false;
        for (matches, (i, _)) in case.into_iter().zip(&rows) {
            if matches {
                seen[*i] = true;
                if arms[*i].guard.is_none() {
                    covered = true;
                    break;
                }
            }
        }
        if !covered {
            return Err(at.error("non-exhaustive", "match leaves an uncovered case"));
        }
    }
    if let Some(i) = seen.iter().position(|v| !*v) {
        return Err(arms[i]
            .body
            .at
            .error("unreachable", "earlier patterns cover this arm"));
    }
    Ok(())
}

struct Coverage<'a> {
    types: &'a Types,
    meter: &'a mut Meter,
    at: Span,
}
impl Coverage<'_> {
    // Each distinct vector represents a class of values matching exactly the same alternatives.
    fn product(&mut self, left: &[Vec<bool>], right: &[Vec<bool>]) -> Result<Vec<Vec<bool>>> {
        let mut out = BTreeSet::new();
        for a in left {
            for b in right {
                let mut row = Vec::with_capacity(a.len());
                for (x, y) in a.iter().zip(b) {
                    self.meter.step(self.at)?;
                    row.push(*x && *y);
                }
                if out.insert(row) {
                    self.meter.charge(a, self.at)?;
                }
            }
        }
        Ok(out.into_iter().collect())
    }
    fn domain(&mut self, t: &Type, ps: &Row<'_>, d: usize) -> Result<Vec<Vec<bool>>> {
        depth(d, self.at)?;
        let any =
            |p: &Option<&Pattern>| matches!(p, None | Some(Pattern::Any {} | Pattern::Bind(_)));
        let wild = ps.iter().map(any).collect::<Vec<_>>();
        if wild.iter().all(|x| *x) {
            return Ok(vec![wild]);
        }
        let mut out = vec![];
        let lit = |v: &serde_json::Value| {
            ps.iter()
                .map(|p| any(p) || matches!(p,Some(Pattern::Lit(l)) if l==v))
                .collect::<Vec<_>>()
        };
        match t {
            Type::Name(n) if n == "bool" => out.extend([lit(&true.into()), lit(&false.into())]),
            Type::OneOf { one_of } => {
                for value in one_of {
                    let row = lit(value);
                    self.meter.charge(&row, self.at)?;
                    out.push(row);
                }
            }
            Type::Name(n) if self.types.contains_key(n) => match &self.types[n].shape {
                Shape::Record { fields } => out = self.fields(ps, fields, None, d)?,
                Shape::Sum { options, .. } => {
                    for o in options {
                        if let Some(v) = &o.literal {
                            let row = lit(v);
                            self.meter.charge(&row, self.at)?;
                            out.push(row);
                        } else if let Some(ty) = &o.untagged {
                            out.push(
                                ps.iter()
                                    .map(|p| {
                                        any(p) || matches!(p,Some(Pattern::Is{ty:t,..}) if t==ty)
                                    })
                                    .collect(),
                            );
                        } else {
                            let tag = format!("{n}.{}", o.tag);
                            out.extend(self.fields(ps, &o.fields, Some(&tag), d)?);
                        }
                        self.meter.step(self.at)?;
                    }
                }
            },
            Type::Tuple { tuple } => {
                out = vec![vec![true; ps.len()]];
                for (i, t) in tuple.iter().enumerate() {
                    let children = ps
                        .iter()
                        .map(|p| match p {
                            Some(Pattern::Tuple(v)) => v.get(i),
                            _ => None,
                        })
                        .collect();
                    let child = self.domain(t, &children, d + 1)?;
                    out = self.product(&out, &child)?;
                }
            }
            Type::List { list } => {
                out.push(wild);
                let sizes = ps
                    .iter()
                    .filter_map(|p| match p {
                        Some(Pattern::List(v)) => Some(v.len()),
                        _ => None,
                    })
                    .collect::<BTreeSet<_>>();
                for size in sizes {
                    let mut variants = vec![
                        ps.iter()
                            .map(|p| any(p) || matches!(p,Some(Pattern::List(v)) if v.len()==size))
                            .collect(),
                    ];
                    for i in 0..size {
                        let children = ps
                            .iter()
                            .map(|p| match p {
                                Some(Pattern::List(v)) if v.len() == size => v.get(i),
                                _ => None,
                            })
                            .collect();
                        let child = self.domain(list, &children, d + 1)?;
                        variants = self.product(&variants, &child)?;
                    }
                    out.extend(variants);
                }
            }
            _ => {
                out.push(wild);
                for p in ps {
                    if let Some(Pattern::Lit(v)) = p {
                        let row = lit(v);
                        self.meter.charge(&row, self.at)?;
                        out.push(row);
                    }
                }
            }
        }
        Ok(out)
    }
    fn fields(
        &mut self,
        ps: &Row<'_>,
        fields: &[Field],
        tag: Option<&str>,
        d: usize,
    ) -> Result<Vec<Vec<bool>>> {
        let mut out = vec![
            ps.iter()
                .map(|p| match p {
                    Some(Pattern::Tag { tag: t, .. }) => tag == Some(t.as_str()),
                    Some(Pattern::Record { .. }) => tag.is_none(),
                    None | Some(Pattern::Any {} | Pattern::Bind(_)) => true,
                    _ => false,
                })
                .collect(),
        ];
        self.meter.charge(&out, self.at)?;
        for f in fields {
            let children = ps
                .iter()
                .map(|p| match p {
                    Some(Pattern::Tag { fields, tag: t, .. }) if tag == Some(t.as_str()) => {
                        fields.get(&f.name)
                    }
                    Some(Pattern::Record { fields, .. }) if tag.is_none() => fields.get(&f.name),
                    _ => None,
                })
                .collect();
            let child = self.domain(&f.ty, &children, d + 1)?;
            out = self.product(&out, &child)?;
        }
        Ok(out)
    }
}
