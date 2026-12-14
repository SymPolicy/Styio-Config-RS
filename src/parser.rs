use crate::{
    Result, Span, depth,
    ir::Type,
    lexer::{Kind, Token, lex},
};
use serde_json::Value;
use std::collections::BTreeMap;

pub struct Ast {
    pub imports: BTreeMap<String, Span>,
    pub overloads: BTreeMap<String, Vec<String>>,
    pub doc: Option<String>,
    pub decls: BTreeMap<String, Decl>,
    pub exports: BTreeMap<String, Span>,
    pub groups: BTreeMap<String, Span>,
    pub settings: Vec<Setting>,
}
pub struct Setting {
    pub root: String,
    pub root_at: Span,
    pub field: Option<String>,
    pub at: Span,
    pub expr: Expr,
}
#[derive(PartialEq)]
enum FieldSite {
    Record,
    Payload,
    Parameter,
}
pub struct Decl {
    pub at: Span,
    pub doc: Option<String>,
    pub kind: DeclKind,
}
pub enum DeclKind {
    Record(Vec<Fld>),
    Sum(Vec<OptionDecl>),
    Binding(Option<(Span, Type)>, Expr),
    Fn(Vec<Fld>, Option<Type>, Expr),
}
pub struct OptionDecl {
    pub at: Span,
    pub tag: String,
    pub fields: Vec<Fld>,
    pub literal: Option<Value>,
    pub untagged: Option<Type>,
    pub doc: Option<String>,
}
pub struct Fld {
    pub name: String,
    pub at: Span,
    pub ty: Type,
    pub optional: bool,
    pub default: Option<Expr>,
    pub guard: Option<Expr>,
    pub doc: Option<String>,
}
pub struct Expr {
    pub at: Span,
    pub kind: AstExpr,
    height: usize,
}
pub struct Label {
    pub name: String,
    pub at: Span,
    pub equals: Option<Span>,
}
pub type Args = Vec<(Option<Label>, Expr)>;
pub enum AstExpr {
    Range(Box<Expr>, Box<Expr>),
    Each(Box<Expr>, String, Box<Expr>),
    Let(String, Box<Expr>, Box<Expr>),
    Function(Vec<Fld>, Box<Expr>),
    Literal(Value),
    Name(String),
    Ref(bool, String),
    List(Vec<Expr>),
    Tuple(Vec<Expr>),
    Dict(Option<Box<Expr>>, Vec<(Expr, Expr)>),
    Update(Box<Expr>, Args),
    Spread(Box<Expr>),
    Format(Vec<ResultPart>),
    Record(Args),
    Field(Box<Expr>, String, Span),
    Call(Box<Expr>, Args),
    Op(&'static str, Vec<Expr>),
    If(Vec<Expr>),
    Match(Vec<Expr>, Vec<Arm>),
}
pub enum ResultPart {
    Text(String),
    Expr(Expr),
}
pub struct Arm {
    pub alts: Vec<Vec<Pat>>,
    pub guard: Option<Expr>,
    pub body: Expr,
}
pub struct Pat {
    pub at: Span,
    pub kind: PatKind,
}
pub enum PatKind {
    Any,
    Lit(Value),
    Name(String),
    Tag(String, Vec<(String, Pat)>, bool),
    Record(Vec<(String, Pat)>, bool),
    List(Vec<Pat>),
    Tuple(Vec<Pat>),
    Is(String, Type),
}

struct Parser<'s> {
    tokens: Vec<Token<'s>>,
    i: usize,
}
pub fn parse(src: &str) -> Result<Ast> {
    Parser {
        tokens: lex(src)?,
        i: 0,
    }
    .module()
}

impl Expr {
    fn inline_first(&mut self, name: &str, value: &mut Option<Expr>) -> Result<()> {
        let first = match &mut self.kind {
            AstExpr::Name(n) if n == name => {
                *self = value.take().unwrap();
                return Ok(());
            }
            AstExpr::Op(_, xs) | AstExpr::If(xs) | AstExpr::Tuple(xs) | AstExpr::List(xs) => {
                xs.first_mut()
            }
            AstExpr::Field(x, ..) => Some(x.as_mut()),
            AstExpr::Call(c, xs) if matches!(c.kind, AstExpr::Name(_)) => {
                xs.first_mut().map(|(_, x)| x)
            }
            _ => None,
        };
        if let Some(x) = first {
            x.inline_first(name, value)?;
            self.height = self.height.max(x.height + 1);
            depth(self.height, self.at)?;
        }
        Ok(())
    }
    fn new(at: Span, kind: AstExpr) -> Result<Self> {
        let h = match &kind {
            AstExpr::Range(a, b) | AstExpr::Each(a, _, b) | AstExpr::Let(_, a, b) => {
                a.height.max(b.height)
            }
            AstExpr::Function(_, body) => body.height,
            AstExpr::Name(_) | AstExpr::Literal(_) | AstExpr::Ref(..) => 0,
            AstExpr::List(v) | AstExpr::Tuple(v) | AstExpr::Op(_, v) | AstExpr::If(v) => {
                v.iter().map(|x| x.height).max().unwrap_or(0)
            }
            AstExpr::Format(v) => v
                .iter()
                .map(|p| match p {
                    ResultPart::Text(_) => 0,
                    ResultPart::Expr(e) => e.height,
                })
                .max()
                .unwrap_or(0),
            AstExpr::Spread(v) => v.height,
            AstExpr::Update(base, a) => a
                .iter()
                .map(|(_, v)| v.height)
                .max()
                .unwrap_or(0)
                .max(base.height),
            AstExpr::Dict(base, v) => v
                .iter()
                .map(|(k, v)| k.height.max(v.height))
                .chain(base.iter().map(|v| v.height))
                .max()
                .unwrap_or(0),
            AstExpr::Record(a) => a.iter().map(|(_, v)| v.height).max().unwrap_or(0),
            AstExpr::Field(v, ..) => v.height,
            AstExpr::Call(c, a) => a
                .iter()
                .map(|(_, v)| v.height)
                .max()
                .unwrap_or(0)
                .max(c.height),
            AstExpr::Match(on, a) => on
                .iter()
                .map(|v| v.height)
                .chain(
                    a.iter()
                        .map(|a| a.body.height.max(a.guard.as_ref().map_or(0, |g| g.height))),
                )
                .max()
                .unwrap_or(0),
        } + 1;
        depth(h, at)?;
        Ok(Self {
            at,
            kind,
            height: h,
        })
    }
}
impl Parser<'_> {
    fn cur(&self) -> &Token<'_> {
        &self.tokens[self.i]
    }
    fn at(&self) -> Span {
        self.cur().at
    }
    fn is(&self, s: &str) -> bool {
        matches!(self.cur().k,Kind::Sym(k)|Kind::Word(k) if k==s)
    }
    fn eat(&mut self, s: &str) -> bool {
        if self.is(s) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn need(&mut self, s: &str) -> Result<()> {
        if self.eat(s) {
            Ok(())
        } else {
            Err(self.at().error("syntax", format!("expected `{s}`")))
        }
    }
    fn name(&mut self) -> Result<String> {
        match self.cur().k {
            Kind::Word(w) if !matches!(w, "true" | "false" | "_" | "__") => {
                let s = w.to_string();
                self.i += 1;
                Ok(s)
            }
            _ => Err(self.at().error("syntax", "expected identifier")),
        }
    }
    fn labelled(&self) -> bool {
        self.labelled_by(":")
    }
    fn labelled_by(&self, separator: &str) -> bool {
        matches!(self.cur().k, Kind::Word(_))
            && self
                .tokens
                .get(self.i + 1)
                .is_some_and(|t| t.k == Kind::Sym(separator))
    }
    fn docs(&mut self, module: bool) -> Option<String> {
        let mut lines = Vec::new();
        while let Kind::Doc(m, text) = self.cur().k {
            if m != module {
                break;
            }
            lines.push(text.to_owned());
            let line = self.at().line;
            self.i += 1;
            if !module && self.at().line > line + 1 {
                lines.clear();
            }
        }
        (!lines.is_empty()).then(|| lines.join("\n"))
    }
    fn seq<T>(&mut self, end: &str, mut f: impl FnMut(&mut Self) -> Result<T>) -> Result<Vec<T>> {
        let mut v = Vec::new();
        while !self.eat(end) {
            v.push(f(self)?);
            if !self.eat(",") {
                self.need(end)?;
                break;
            }
        }
        Ok(v)
    }
    fn module(&mut self) -> Result<Ast> {
        let mut ast = Ast {
            imports: BTreeMap::new(),
            overloads: BTreeMap::new(),
            doc: self.docs(true),
            decls: BTreeMap::new(),
            exports: BTreeMap::new(),
            groups: BTreeMap::new(),
            settings: Vec::new(),
        };
        let mut exported = false;
        let mut errors = vec![];
        while self.cur().k != Kind::End {
            let start = self.i;
            if let Err(error) = self.declaration(&mut ast, &mut exported) {
                // A line-leading `#` inside a match is not a new declaration.
                let failed = self.i;
                let unclaimed = self.is("=");
                if !unclaimed {
                    errors.push(error);
                }
                self.i = start;
                let mut braces = 0usize;
                while self.cur().k != Kind::End {
                    if self.i > start
                        && self.i >= failed
                        && braces == 0
                        && self.tokens[self.i - 1].at.line < self.at().line
                        && (self.is("#")
                            || self.is("__")
                            || self.is("@")
                            || self.labelled()
                            || matches!(self.cur().k, Kind::Word(_))
                                && self.tokens[self.i + 1].k == Kind::Sym(":="))
                    {
                        break;
                    }
                    if unclaimed && self.i >= failed && self.is("=") {
                        errors.push(crate::lexer::unexpected(self.at()));
                    }
                    if self.is("{") {
                        braces += 1;
                    } else if self.is("}") {
                        braces = braces.saturating_sub(1);
                    }
                    self.i += 1;
                }
            }
        }
        if ast.groups.is_empty() {
            errors.extend(ast.settings.iter().map(|s| crate::lexer::unexpected(s.at)));
        } else if !exported {
            ast.exports.clone_from(&ast.groups);
            exported = true;
        }
        crate::diagnostics(errors)?;
        if !exported {
            return Err(self
                .at()
                .error("export", "module requires explicit @export list"));
        }
        Ok(ast)
    }
    fn declaration(&mut self, ast: &mut Ast, exported: &mut bool) -> Result<()> {
        let doc = self.docs(false);
        if self.cur().k == Kind::End {
            return Ok(());
        }
        let at = self.at();
        let (name, kind) = if self.eat("__") {
            self.need(":")?;
            let name = self.name()?;
            self.need(":=")?;
            let k = if self.eat("(") {
                DeclKind::Record(self.fields(FieldSite::Record)?)
            } else {
                self.need("{")?;
                let tags = self.seq("}", |p| {
                    let doc = p.docs(false);
                    let mut opt = OptionDecl {
                        at: p.at(),
                        tag: String::new(),
                        fields: vec![],
                        literal: None,
                        untagged: None,
                        doc,
                    };
                    if p.eat("_") {
                        p.need(":")?;
                        opt.untagged = Some(p.ty(0)?);
                    } else if matches!(p.cur().k, Kind::Text(_) | Kind::Num(_) | Kind::Sym("-")) {
                        opt.literal = Some(p.option_literal()?);
                    } else {
                        opt.tag = p.name()?;
                        opt.fields = if p.eat("(") {
                            p.fields(FieldSite::Payload)?
                        } else {
                            Vec::new()
                        };
                    }
                    Ok(opt)
                })?;
                if tags.is_empty() {
                    return Err(at.error("shape", "sum needs an option"));
                }
                DeclKind::Sum(tags)
            };
            (name, k)
        } else if self.eat("#") {
            let n = self.name()?;
            let ret = if self.eat(":") {
                Some(self.ty(0)?)
            } else {
                None
            };
            let unique = self.eat(":=");
            if ret.is_some() && !unique {
                return Err(at.error("syntax", "expected unique binding"));
            }
            let params = if !unique && self.is("=>") {
                Vec::new()
            } else {
                self.need("(")?;
                self.fields(FieldSite::Parameter)?
            };
            let body = if self.eat("?=") {
                let on = params
                    .iter()
                    .map(|f| Expr::new(f.at, AstExpr::Name(f.name.clone())))
                    .collect::<Result<_>>()?;
                self.match_body(on, 0, at)?
            } else {
                if unique || !self.eat(":=") {
                    self.need("=>")?;
                }
                self.body(0)?
            };
            let n = if unique {
                n
            } else {
                if ast.decls.contains_key(&n) && !ast.overloads.contains_key(&n) {
                    return Err(at.error("duplicate", "cannot overload unique binding"));
                }
                let members = ast.overloads.entry(n.clone()).or_default();
                let key = if members.is_empty() {
                    n
                } else {
                    format!("{n}#{}", members.len())
                };
                members.push(key.clone());
                key
            };
            (n, DeclKind::Fn(params, ret, body))
        } else if self.eat("@") {
            if self.eat("import") {
                self.need("{")?;
                for (path, at) in self.seq("}", |p| {
                    let mut at = p.at();
                    let mut path = p.name()?;
                    while p.is("/") || p.is("-") {
                        path.push(if p.eat("/") {
                            '/'
                        } else {
                            p.need("-")?;
                            '-'
                        });
                        path.push_str(&p.name()?);
                    }
                    at.end = p.tokens[p.i - 1].at.end;
                    Ok((path, at))
                })? {
                    if ast.imports.insert(path, at).is_some() {
                        return Err(at.error("duplicate", "duplicate import"));
                    }
                }
                return Ok(());
            }
            self.need("export")?;
            if *exported {
                return Err(at.error("export", "unexpected or repeated export list"));
            }
            *exported = true;
            self.need("{")?;
            for (s, p) in self.seq("}", |p| Ok((p.at(), p.name()?)))? {
                if ast.exports.insert(p, s).is_some() {
                    return Err(s.error("duplicate", "repeated export"));
                }
            }
            return Ok(());
        } else {
            let name = self.name()?;
            if self.is(".") || self.is("=") {
                let dotted = self.eat(".");
                let pos = self.at();
                let field = if dotted {
                    ast.groups.entry(name.clone()).or_insert(at);
                    Some(self.name()?)
                } else {
                    None
                };
                self.need("=")?;
                ast.settings.push(Setting {
                    root: name,
                    root_at: at,
                    field,
                    at: pos,
                    expr: self.expr(0, 0)?,
                });
                return Ok(());
            }
            let t = if self.eat(":") {
                Some((self.at(), self.ty(0)?))
            } else {
                None
            };
            self.need(":=")?;
            (name, DeclKind::Binding(t, self.expr(0, 0)?))
        };
        if ast
            .decls
            .insert(name.clone(), Decl { at, doc, kind })
            .is_some()
        {
            return Err(at.error("duplicate", format!("duplicate declaration `{name}`")));
        }
        Ok(())
    }
    fn fields(&mut self, site: FieldSite) -> Result<Vec<Fld>> {
        let param = site == FieldSite::Parameter;
        let mut seen = std::collections::BTreeSet::new();
        let mut defaulted = false;
        let fields = self.seq(")", |p| {
            let doc = p.docs(false);
            let at = p.at();
            let name = p.name()?;
            if !seen.insert(name.clone()) {
                return Err(at.error("duplicate", "repeated field or parameter"));
            }
            let optional = !param && p.eat("?");
            p.need(":")?;
            let ty = p.ty(0)?;
            let default = if p.eat(":=") {
                Some(p.expr(0, 0)?)
            } else {
                None
            };
            if optional && default.is_some() || param && defaulted && default.is_none() {
                return Err(at.error("shape", "invalid optional or defaulted field ordering"));
            }
            let guard = if site == FieldSite::Payload && p.eat("?") {
                p.need("(")?;
                let g = p.expr(0, 0)?;
                p.need(")")?;
                Some(g)
            } else {
                None
            };
            defaulted |= default.is_some();
            Ok(Fld {
                name,
                ty,
                at,
                optional,
                default,
                guard,
                doc,
            })
        })?;
        if !param && fields.is_empty() {
            return Err(self.at().error("shape", "expected at least one field"));
        }
        Ok(fields)
    }
    fn ty(&mut self, d: usize) -> Result<Type> {
        depth(d, self.at())?;
        if self.eat("#") {
            self.need("(")?;
            let params = self.seq(")", |p| p.ty(d + 1))?;
            self.need(":")?;
            return Ok(Type::Function {
                function: crate::ir::FunctionType {
                    params,
                    result: Box::new(self.ty(d + 1)?),
                },
            });
        }
        if self.eat("(") {
            let tuple = self.seq(")", |p| p.ty(d + 1))?;
            if tuple.len() < 2 {
                return Err(self
                    .at()
                    .error("type", "tuple type requires two or more elements"));
            }
            return Ok(Type::Tuple { tuple });
        }
        if self.eat("{") {
            let at = self.at();
            let one_of = self.seq("}", Self::option_literal)?;
            if one_of.is_empty()
                || !(one_of.iter().all(Value::is_string)
                    || one_of.iter().all(|v| v.is_number() && !v.is_f64()))
            {
                return Err(at.error(
                    "shape",
                    "expected literals with one string or integer base type",
                ));
            }
            let uniq: std::collections::HashSet<_> = one_of.iter().collect();
            if uniq.len() != one_of.len() {
                return Err(at.error("duplicate", "repeated literal option"));
            }
            return Ok(Type::OneOf { one_of });
        }
        let n = self.name()?;
        if self.eat("[") {
            let key_at = self.at();
            let t = self.ty(d + 1)?;
            let r = match n.as_str() {
                "list" => Type::list(t),
                "dict" => {
                    self.need(",")?;
                    if t != Type::name("string") {
                        return Err(key_at.error("type", "IR dictionaries require string keys"));
                    }
                    Type::dict(self.ty(d + 1)?)
                }
                _ => return Err(self.at().error("type", "unknown type constructor")),
            };
            self.need("]")?;
            Ok(r)
        } else {
            Ok(Type::Name(n))
        }
    }
    fn option_literal(&mut self) -> Result<Value> {
        let at = self.at();
        let v = self.literal()?;
        if v.is_number() && !v.is_f64() && !v.is_i64() {
            return Err(at.error("integer-range", "integer option outside i64"));
        }
        Ok(v)
    }
    fn literal(&mut self) -> Result<Value> {
        let at = self.at();
        let neg = self.eat("-");
        let value = match &self.cur().k {
            Kind::Text(s) if !neg => Value::String(s.clone()),
            Kind::Word("true" | "false") if !neg => Value::Bool(self.is("true")),
            Kind::Num(s) => {
                let raw = if neg { format!("-{s}") } else { s.to_string() };
                if s.contains(['.', 'e', 'E']) {
                    let n = raw
                        .parse::<f64>()
                        .map_err(|_| at.error("float", "invalid float"))?;
                    if !n.is_finite() {
                        return Err(at.error("float", "non-finite float"));
                    }
                    Value::from(n)
                } else if neg {
                    Value::from(
                        raw.parse::<i128>()
                            .map_err(|_| at.error("integer-range", "outside i128"))?,
                    )
                } else {
                    Value::from(
                        raw.parse::<u128>()
                            .map_err(|_| at.error("integer-range", "outside u128"))?,
                    )
                }
            }
            _ => return Err(at.error("syntax", "expected scalar literal")),
        };
        self.i += 1;
        Ok(value)
    }
    fn args(&mut self, d: usize, call: bool) -> Result<Args> {
        self.seq(")", |p| {
            let label = if p.labelled() || call && p.labelled_by("=") {
                let at = p.at();
                let name = p.name()?;
                let equals = p.is("=").then(|| p.at());
                p.i += 1;
                Some(Label { name, at, equals })
            } else {
                None
            };
            Ok((label, p.expr(0, d + 1)?))
        })
    }
    fn body(&mut self, d: usize) -> Result<Expr> {
        if !self.is("{")
            || !matches!(
                self.tokens.get(self.i + 1).map(|t| &t.k),
                Some(Kind::Sym("<|"))
            ) && !matches!(
                self.tokens.get(self.i + 2).map(|t| &t.k),
                Some(Kind::Sym(":="))
            )
        {
            return self.expr(0, d);
        }
        let at = self.at();
        self.i += 1;
        let binding = if self.is("<|") {
            None
        } else {
            let name = self.name()?;
            self.need(":=")?;
            Some((name, self.expr(0, d + 1)?))
        };
        self.need("<|")?;
        let start = self.i;
        let mut body = self.expr(0, d + 1)?;
        self.need("}")?;
        if let Some((name, value)) = binding {
            // Only a single, unconditional first use may move without changing
            // failure order or repeating the bound expression.
            let tokens = &self.tokens[start..self.i];
            let uses = tokens
                .iter()
                .filter(|t| matches!(t.k,Kind::Word(w) if w==name))
                .count();
            // Interpolated identifiers are lexed in a separate token stream.
            let interpolated = tokens.iter().any(
                |t| matches!(&t.k,Kind::Text(raw) if raw.contains('{') && raw.contains(&name)),
            );
            let mut value = Some(value);
            if uses == 1 && !interpolated {
                body.inline_first(&name, &mut value)?;
            }
            if let Some(value) = value {
                return Expr::new(at, AstExpr::Let(name, Box::new(value), Box::new(body)));
            }
        }
        Ok(body)
    }
    fn expr(&mut self, min: u8, d: usize) -> Result<Expr> {
        let at = self.at();
        depth(d, at)?;
        let k = if self.eat("#") {
            self.need("(")?;
            let mut names = std::collections::BTreeSet::new();
            let params = self.seq(")", |p| {
                let at = p.at();
                let name = p.name()?;
                if !names.insert(name.clone()) {
                    return Err(at.error("duplicate", "duplicate parameter"));
                }
                p.need(":")?;
                Ok(Fld {
                    name,
                    ty: p.ty(d + 1)?,
                    at,
                    optional: false,
                    default: None,
                    guard: None,
                    doc: None,
                })
            })?;
            self.need("=>")?;
            AstExpr::Function(params, Box::new(self.body(d + 1)?))
        } else if self.eat("(") {
            if self.eat("..") {
                let base = self.expr(0, d + 1)?;
                self.need(",")?;
                if !self.labelled() {
                    return Err(self.at().error("syntax", "expected field override"));
                }
                AstExpr::Update(Box::new(base), self.args(d, false)?)
            } else if self.labelled() {
                AstExpr::Record(self.args(d, false)?)
            } else {
                let e = self.expr(0, d + 1)?;
                if self.eat(",") {
                    let mut v = vec![e];
                    v.extend(self.seq(")", |p| p.expr(0, d + 1))?);
                    if v.len() < 2 {
                        return Err(at.error("syntax", "expected tuple elements"));
                    }
                    AstExpr::Tuple(v)
                } else {
                    self.need(")")?;
                    return self.postfix(e, min, d);
                }
            }
        } else if self.eat("[") {
            let item = |p: &mut Self| {
                let at = p.at();
                if p.eat("..") {
                    Expr::new(at, AstExpr::Spread(Box::new(p.expr(0, d + 1)?)))
                } else {
                    p.expr(0, d + 1)
                }
            };
            if self.eat("]") {
                AstExpr::List(vec![])
            } else {
                let first = item(self)?;
                if !matches!(first.kind, AstExpr::Spread(_)) && self.eat("..") {
                    let last = self.expr(0, d + 1)?;
                    self.need("]")?;
                    AstExpr::Range(Box::new(first), Box::new(last))
                } else {
                    let mut items = vec![first];
                    if self.eat(",") {
                        items.extend(self.seq("]", item)?);
                    } else {
                        self.need("]")?;
                    }
                    AstExpr::List(items)
                }
            }
        } else if self.is("dict") && self.tokens[self.i + 1].k == Kind::Sym("{") {
            self.i += 2;
            let from = if self.eat("..") {
                let e = self.expr(0, d + 1)?;
                self.need(",")?;
                if self.is("}") {
                    return Err(at.error("syntax", "expected dictionary override"));
                }
                Some(Box::new(e))
            } else {
                None
            };
            AstExpr::Dict(
                from,
                self.seq("}", |p| {
                    let k = p.expr(0, d + 1)?;
                    p.need(":")?;
                    Ok((k, p.expr(0, d + 1)?))
                })?,
            )
        } else if self.is("@")
            && matches!(self.tokens[self.i + 1].k, Kind::Word("export" | "import"))
        {
            return Err(at.error("syntax", "expected expression before declaration"));
        } else if self.eat("@") {
            let env = self.is("env");
            if !env && !self.is("secret") {
                return Err(at.error(
                    "effect",
                    "only opaque environment and secret references are pure",
                ));
            }
            self.i += 1;
            self.need("(")?;
            let Kind::Text(n) = &self.cur().k else {
                return Err(self
                    .at()
                    .error("reference", "reference name must be a string literal"));
            };
            let n = n.clone();
            self.i += 1;
            self.need(")")?;
            let valid = if env {
                n.as_bytes()
                    .first()
                    .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
                    && n.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            } else {
                let start = |c: u8| c.is_ascii_lowercase() || c.is_ascii_digit();
                n.len() <= crate::limits::MAX_SECRET_REF_BYTES
                    && n.as_bytes().first().is_some_and(|c| start(*c))
                    && n.bytes().all(|c| start(c) || b"._/-".contains(&c))
            };
            if !valid {
                return Err(at.error("reference", "invalid reference name"));
            }
            AstExpr::Ref(env, n)
        } else if self.eat("?|") {
            let attempt = self.expr(2, d + 1)?;
            if !matches!(
                attempt.kind,
                AstExpr::Call(..) | AstExpr::Record(_) | AstExpr::Update(..)
            ) {
                return Err(at.error(
                    "syntax",
                    "`?|` requires a construction or guarded operation",
                ));
            }
            self.need("|")?;
            // Leave an enclosing arm's `|` to its owner, without raising the
            // precedence of arithmetic or logical operators inside the fallback.
            AstExpr::Op("recover", vec![attempt, self.expr(min.min(2), d + 1)?])
        } else if self.eat("$") {
            let Kind::Text(raw) = &self.cur().k else {
                return Err(at.error("syntax", "expected format string"));
            };
            let mut tail = raw.as_str();
            let mut parts = vec![];
            while let Some((prefix, after)) = tail.split_once('{') {
                if !prefix.is_empty() {
                    parts.push(ResultPart::Text(prefix.into()));
                }
                let (part, next) = after
                    .split_once('}')
                    .ok_or_else(|| at.error("syntax", "unclosed interpolation"))?;
                let mut tokens = lex(part)?;
                let offset = raw.len() - after.len() + 2;
                for token in &mut tokens {
                    token.at.start += at.start + offset;
                    token.at.end += at.start + offset;
                    token.at.line = at.line;
                    token.at.column += at.column + raw[..offset - 2].chars().count() + 1;
                }
                let mut parser = Parser { tokens, i: 0 };
                let expr = parser.expr(0, d + 1)?;
                if parser.cur().k != Kind::End {
                    return Err(parser.at().error("syntax", "invalid interpolation"));
                }
                parts.push(ResultPart::Expr(expr));
                tail = next;
            }
            if !tail.is_empty() {
                parts.push(ResultPart::Text(tail.into()));
            }
            self.i += 1;
            AstExpr::Format(parts)
        } else if self.eat("?") {
            self.need("(")?;
            let c = self.expr(0, d + 1)?;
            self.need(")")?;
            self.need("=>")?;
            let a = self.expr(2, d + 1)?;
            self.need("|")?;
            AstExpr::If(vec![c, a, self.expr(min.min(2), d + 1)?])
        } else if self.is("!") || self.is("-") && !matches!(self.tokens[self.i + 1].k, Kind::Num(_))
        {
            let op = if self.eat("!") {
                "not"
            } else {
                self.i += 1;
                "neg"
            };
            AstExpr::Op(op, vec![self.expr(9, d + 1)?])
        } else if matches!(
            self.cur().k,
            Kind::Num(_) | Kind::Text(_) | Kind::Word("true" | "false") | Kind::Sym("-")
        ) {
            AstExpr::Literal(self.literal()?)
        } else {
            AstExpr::Name(self.name()?)
        };
        let e = Expr::new(at, k)?;
        self.postfix(e, min, d)
    }
    fn postfix(&mut self, mut e: Expr, min: u8, d: usize) -> Result<Expr> {
        loop {
            let at = self.at();
            if self.is(">")
                && self
                    .tokens
                    .get(self.i + 1)
                    .is_some_and(|t| matches!(t.k, Kind::Sym(">")) && t.at.start == at.start + 1)
            {
                if min != 0 {
                    break;
                }
                self.i += 2;
                if self.at().line != at.line {
                    return Err(at.error("syntax", "expected consumer on same line"));
                }
                self.need("#")?;
                self.need("(")?;
                let name = self.name()?;
                self.need(")")?;
                self.need("=>")?;
                let body = self.body(d + 1)?;
                e = Expr::new(at, AstExpr::Each(Box::new(e), name, Box::new(body)))?;
                continue;
            }
            if self.eat(".") {
                let member = self.at();
                let name = self.name()?;
                let assignment = self.at();
                if matches!(e.kind, AstExpr::Name(_)) && self.eat("=") {
                    return Err(assignment.error("syntax", "group assignment must be top level"));
                }
                e = Expr::new(at, AstExpr::Field(Box::new(e), name, member))?;
                continue;
            }
            if self.is("(") && at.line == self.tokens[self.i - 1].at.line {
                self.i += 1;
                let args = self.args(d, true)?;
                e = Expr::new(at, AstExpr::Call(Box::new(e), args))?;
                continue;
            }
            if min == 0 && self.eat("?=") {
                e = self.match_body(vec![e], d + 1, at)?;
                continue;
            }
            let (bp, op) = match self.cur().k {
                Kind::Sym(s) => match s {
                    "|" => (1, "fallback"),
                    "||" => (2, "or"),
                    "&&" => (3, "and"),
                    "==" => (4, "eq"),
                    "!=" => (4, "ne"),
                    "<" => (5, "lt"),
                    "<=" => (5, "le"),
                    ">" => (5, "gt"),
                    ">=" => (5, "ge"),
                    "+" => (6, "add"),
                    "-" => (6, "sub"),
                    "*" => (7, "mul"),
                    "/" => (7, "div"),
                    "%" => (7, "rem"),
                    _ => break,
                },
                _ => break,
            };
            if bp < min {
                break;
            }
            self.i += 1;
            let rhs = self.expr(bp + 1, d + 1)?;
            e = Expr::new(at, AstExpr::Op(op, vec![e, rhs]))?;
        }
        Ok(e)
    }
    fn match_body(&mut self, on: Vec<Expr>, d: usize, at: Span) -> Result<Expr> {
        depth(d, at)?;
        depth(on.len(), at)?;
        if on.is_empty() {
            return Err(at.error("match", "expected scrutinee"));
        }
        self.need("{")?;
        let mut arms = Vec::new();
        while !self.eat("}") {
            let mut alts = Vec::new();
            loop {
                let pats = if on.len() > 1 && self.eat("(") {
                    self.seq(")", Self::pat)?
                } else if on.len() > 1 && self.eat("_") {
                    (0..on.len())
                        .map(|_| Pat {
                            at,
                            kind: PatKind::Any,
                        })
                        .collect()
                } else {
                    vec![self.pat()?]
                };
                if pats.len() != on.len() {
                    return Err(at.error("match", "pattern arity mismatch"));
                }
                alts.push(pats);
                if !self.eat(",") {
                    break;
                }
            }
            let guard = if self.eat("?") {
                self.need("(")?;
                let g = self.expr(0, d + 1)?;
                self.need(")")?;
                Some(g)
            } else {
                None
            };
            self.need("=>")?;
            let body = self.expr(0, d + 1)?;
            arms.push(Arm { alts, guard, body });
        }
        Expr::new(at, AstExpr::Match(on, arms))
    }
    fn pat(&mut self) -> Result<Pat> {
        self.nested_pat(0)
    }
    fn nested_pat(&mut self, d: usize) -> Result<Pat> {
        let at = self.at();
        depth(d, at)?;
        let kind = if self.eat("_") {
            PatKind::Any
        } else if self.eat("[") {
            PatKind::List(self.seq("]", |p| p.nested_pat(d + 1))?)
        } else if self.eat("(") {
            if self.labelled() || self.is("..") {
                let (fields, rest) = self.pat_fields(d)?;
                PatKind::Record(fields, rest)
            } else {
                PatKind::Tuple(self.seq(")", |p| p.nested_pat(d + 1))?)
            }
        } else if matches!(
            self.cur().k,
            Kind::Num(_) | Kind::Text(_) | Kind::Word("true" | "false") | Kind::Sym("-")
        ) {
            PatKind::Lit(self.literal()?)
        } else {
            let mut name = self.name()?;
            if self.eat(".") {
                name.push('.');
                name.push_str(&self.name()?);
            }
            if self.eat("(") {
                let (fields, rest) = self.pat_fields(d)?;
                PatKind::Tag(name, fields, rest)
            } else if self.eat(":") {
                PatKind::Is(name, self.ty(d + 1)?)
            } else {
                PatKind::Name(name)
            }
        };
        Ok(Pat { at, kind })
    }
    fn pat_fields(&mut self, d: usize) -> Result<(Vec<(String, Pat)>, bool)> {
        let mut fields = vec![];
        while !self.eat(")") {
            let at = self.at();
            if self.eat("..") {
                self.eat(",");
                self.need(")")?;
                return Ok((fields, true));
            }
            let key = self.name()?;
            let pat = if self.eat(":") {
                self.nested_pat(d + 1)?
            } else {
                Pat {
                    at,
                    kind: PatKind::Name(key.clone()),
                }
            };
            fields.push((key, pat));
            if !self.eat(",") {
                self.need(")")?;
                break;
            }
        }
        Ok((fields, false))
    }
}
