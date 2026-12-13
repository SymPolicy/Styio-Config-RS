//! Serde representation of Styio IR v1. Struct field order is wire significant.
use crate::{Diagnostic, MAX_BYTES, ORIGIN, Span};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Type {
    Name(String),
    List {
        list: Box<Type>,
    },
    Dict {
        dict: DictType,
    },
    Tuple {
        tuple: Vec<Type>,
    },
    OneOf {
        one_of: Vec<Value>,
    },
    Function {
        #[serde(rename = "fn")]
        function: FunctionType,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FunctionType {
    pub params: Vec<Type>,
    pub result: Box<Type>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DictType {
    pub key: Box<Type>,
    pub value: Box<Type>,
}
impl Type {
    pub(crate) fn check_depth(&self, d: usize, at: Span) -> crate::Result<()> {
        crate::depth(d, at)?;
        match self {
            Self::Function { function } => function
                .params
                .iter()
                .chain([function.result.as_ref()])
                .try_for_each(|t| t.check_depth(d + 1, at)),
            Self::List { list } => list.check_depth(d + 1, at),
            Self::Dict { dict } => dict.value.check_depth(d + 1, at),
            Self::Tuple { tuple } => tuple.iter().try_for_each(|x| x.check_depth(d + 1, at)),
            _ => Ok(()),
        }
    }
    pub(crate) fn name(n: &str) -> Self {
        Self::Name(n.into())
    }
    pub(crate) fn list(t: Self) -> Self {
        Self::List { list: Box::new(t) }
    }
    pub(crate) fn dict(t: Self) -> Self {
        Self::Dict {
            dict: DictType {
                key: Box::new(Self::name("string")),
                value: Box::new(t),
            },
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Module {
    pub styio_ir: u32,
    pub edition: String,
    pub module: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    pub types: BTreeMap<String, TypeEntry>,
    pub values: BTreeMap<String, ValueEntry>,
    pub callables: BTreeMap<String, Vec<Callable>>,
    #[serde(skip)]
    pub(crate) literals: BTreeMap<Vec<u8>, Callable>,
}

impl Module {
    pub fn canonical_bytes(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("IR has only string object keys")
    }
    pub fn digest_sha256(&self) -> [u8; 32] {
        Sha256::digest(self.canonical_bytes()).into()
    }
    /// Reject integers outside the range interoperable with binary64-only readers.
    pub fn safe_integer_bytes(&self) -> Result<Vec<u8>, Diagnostic> {
        let value = serde_json::to_value(self).map_err(|e| ORIGIN.error("json", e.to_string()))?;
        fn check(v: &Value) -> bool {
            match v {
                Value::Number(n) => {
                    n.is_f64() || n.as_i64().is_some_and(|n| n.unsigned_abs() < (1 << 53))
                }
                Value::Array(a) => a.iter().all(check),
                Value::Object(o) => o.values().all(check),
                _ => true,
            }
        }
        if check(&value) {
            Ok(serde_json::to_vec(&value).expect("JSON value is serializable"))
        } else {
            Err(ORIGIN.error(
                "unsafe-integer",
                "integer is not JSON safe for binary64 hosts",
            ))
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TypeEntry {
    #[serde(flatten)]
    pub shape: Shape,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    Record {
        fields: Vec<Field>,
    },
    Sum {
        options: Vec<OptionEntry>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ordered: bool,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Field {
    pub name: String,
    #[serde(rename = "type")]
    pub ty: Type,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guard: Option<Expr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OptionEntry {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tag: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<Field>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub literal: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub untagged: Option<Type>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ValueEntry {
    #[serde(rename = "type")]
    pub ty: Type,
    pub value: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Callable {
    pub params: Vec<Field>,
    pub result: Type,
    pub body: Expr,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub doc: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Expr {
    #[serde(flatten)]
    pub node: Node,
    #[serde(skip)]
    pub(crate) at: Span,
}

pub type Fields<T> = indexmap::IndexMap<String, T>;
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Node {
    // Compiler-only. The emission pass must fold it or report the range site.
    #[doc(hidden)]
    #[serde(skip)]
    PendingRange(Box<[Expr; 2]>),
    Fn(Box<Callable>),
    Lit {
        #[serde(rename = "type")]
        ty: Type,
        value: Value,
    },
    Param(String),
    Local(String),
    Field {
        of: Box<Expr>,
        name: String,
    },
    FieldOr {
        of: Box<Expr>,
        name: String,
        #[serde(rename = "else")]
        fallback: Box<Expr>,
    },
    Record {
        #[serde(rename = "type")]
        ty: Type,
        fields: Fields<Expr>,
    },
    Variant {
        tag: String,
        fields: Fields<Expr>,
    },
    List(Vec<Item>),
    Update {
        of: Box<Expr>,
        fields: Fields<Expr>,
        #[serde(skip)]
        owner: String,
    },
    Fmt(Vec<Part>),
    Recover {
        #[serde(rename = "try")]
        attempt: Box<Expr>,
        #[serde(rename = "else")]
        fallback: Box<Expr>,
    },
    CallValue {
        #[serde(rename = "fn")]
        function: Box<Expr>,
        args: Vec<Expr>,
    },
    Each {
        over: Box<Expr>,
        bind: Pattern,
        body: Box<Expr>,
    },
    Tuple(Vec<Expr>),
    Dict {
        #[serde(skip_serializing_if = "Option::is_none")]
        from: Option<Box<Expr>>,
        entries: Vec<(Expr, Expr)>,
    },
    Op {
        name: String,
        #[serde(rename = "type")]
        ty: Type,
        args: Vec<Expr>,
    },
    If {
        cond: Box<Expr>,
        then: Box<Expr>,
        #[serde(rename = "else")]
        other: Box<Expr>,
    },
    Call {
        #[serde(rename = "fn")]
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        member: Option<usize>,
        args: Vec<Expr>,
    },
    Match {
        on: Vec<Expr>,
        arms: Vec<Arm>,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Item {
    Item(Expr),
    Spread(Expr),
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    Text(String),
    Expr(Expr),
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Arm {
    pub alts: Vec<Vec<Pattern>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guard: Option<Expr>,
    pub body: Expr,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pattern {
    Any {},
    Lit(Value),
    Bind(String),
    Is {
        #[serde(rename = "type")]
        ty: Type,
        bind: String,
    },
    List(Vec<Pattern>),
    Tuple(Vec<Pattern>),
    Record {
        fields: Fields<Pattern>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        rest: bool,
    },
    Tag {
        tag: String,
        fields: Fields<Pattern>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        rest: bool,
    },
}

pub(crate) struct Meter {
    steps: usize,
    pub(crate) depth: usize,
    materialized: usize,
}
impl Default for Meter {
    fn default() -> Self {
        Self {
            steps: crate::limits::DEFAULT_STEPS,
            depth: crate::DEPTH,
            materialized: crate::limits::MATERIALIZATION_BUDGET,
        }
    }
}
impl Meter {
    #[cfg(feature = "eval")]
    pub(crate) fn bounded(steps: usize, depth: usize) -> Self {
        Self {
            steps,
            depth: depth.min(crate::DEPTH),
            ..Self::default()
        }
    }
    pub(crate) fn step(&mut self, at: Span) -> crate::Result<()> {
        self.steps(1, at)
    }
    pub(crate) fn steps(&mut self, count: usize, at: Span) -> crate::Result<()> {
        self.steps = self
            .steps
            .checked_sub(count)
            .ok_or_else(|| at.error("budget", "evaluation step limit exceeded"))?;
        Ok(())
    }
    pub(crate) fn reserve_bytes(&mut self, bytes: usize, at: Span) -> crate::Result<()> {
        if bytes > self.materialized.min(MAX_BYTES) {
            return Err(at.error("size", "IR or materialization budget exceeded"));
        }
        self.materialized -= bytes;
        Ok(())
    }
    pub(crate) fn charge(&mut self, item: &impl Serialize, at: Span) -> crate::Result<()> {
        let bytes = Self::size(item, self.materialized.min(MAX_BYTES), at)?;
        self.materialized -= bytes;
        Ok(())
    }
    pub(crate) fn size(item: &impl Serialize, limit: usize, at: Span) -> crate::Result<usize> {
        struct Counter(usize);
        impl std::io::Write for Counter {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                self.0 = self
                    .0
                    .checked_sub(b.len())
                    .ok_or_else(|| std::io::Error::other("size limit"))?;
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut remaining = Counter(limit);
        serde_json::to_writer(&mut remaining, item)
            .map_err(|_| at.error("size", "IR or materialization budget exceeded"))?;
        Ok(limit - remaining.0)
    }
}
