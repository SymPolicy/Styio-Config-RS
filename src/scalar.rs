use crate::{Result, Span, ir::Type};
use regex_syntax::ast::{self, Ast};
use serde_json::{Value, json};

pub(crate) fn arity(name: &str) -> Option<usize> {
    match name {
        "duration" | "timestamp" | "time_zone" | "url" | "uuid" | "byte_size" | "regex"
        | "glob" => Some(1),
        "time_window" => Some(3),
        _ => None,
    }
}

pub(crate) fn field(name: &str, key: &str) -> Option<Type> {
    Some(Type::name(match (name, key) {
        ("duration", "seconds") | ("byte_size", "bytes") => "u64",
        ("timestamp", "seconds") => "i64",
        ("duration" | "timestamp", "nanos") => "u32",
        ("url", "port") => "u16",
        ("url", "scheme" | "host" | "path" | "query" | "fragment")
        | ("time_zone", "name")
        | ("uuid", "uuid")
        | ("regex" | "glob", "pattern") => "string",
        ("time_window", "zone") => "time_zone",
        ("time_window", "start" | "end") => "duration",
        _ => return None,
    }))
}

pub(crate) fn construct(name: &str, args: &[Value], at: Span) -> Result<Value> {
    if arity(name) != Some(args.len()) || !args.iter().all(Value::is_string) {
        return Err(at.error("construction", "invalid checked constructor arguments"));
    }
    let text = |i: usize| args[i].as_str().unwrap();
    let s = text(0);
    let value = match name {
        "duration" => duration(s),
        "timestamp" => timestamp(s),
        "time_zone" => zone(s),
        "url" => {
            if authority(s).is_some_and(|a| a.contains('@')) {
                return Err(at.error(
                    "construction",
                    "URL user information is forbidden; use @secret",
                ));
            }
            parse_url(s)
        }
        "uuid" if uuid(s) => Some(json!({"uuid": s.to_ascii_lowercase()})),
        "byte_size" => bytes(s).map(|n| json!({"bytes": n})),
        "regex" | "glob" if pattern(name, s) => Some(json!({"pattern": s})),
        "time_window" => match (zone(s), clock(text(1)), clock(text(2))) {
            (Some(zone), Some(start), Some(end)) => {
                Some(json!({"zone":zone,"start":start,"end":end}))
            }
            _ => None,
        },
        _ => None,
    };
    value.ok_or_else(|| at.error("construction", format!("invalid {name} value")))
}

fn quantity(s: &str) -> Option<(u64, &str)> {
    let i = s.find(|c: char| !c.is_ascii_digit())?;
    Some((s[..i].parse().ok()?, &s[i..]))
}

fn duration(mut s: &str) -> Option<Value> {
    const SECOND: u128 = 1_000_000_000;
    let mut total = 0u128;
    let mut previous = u128::MAX;
    while !s.is_empty() {
        let (n, rest) = quantity(s)?;
        let i = rest
            .find(|c: char| !c.is_ascii_alphabetic())
            .unwrap_or(rest.len());
        let unit = match &rest[..i] {
            "d" => 86400 * SECOND,
            "h" => 3600 * SECOND,
            "m" => 60 * SECOND,
            "s" => SECOND,
            "ms" => 1_000_000,
            "us" => 1_000,
            "ns" => 1,
            _ => return None,
        };
        if unit >= previous {
            return None;
        }
        total += u128::from(n) * unit;
        previous = unit;
        s = &rest[i..];
    }
    if previous == u128::MAX {
        return None;
    }
    let seconds = u64::try_from(total / SECOND).ok()?;
    Some(json!({"seconds": seconds, "nanos": (total % SECOND) as u32}))
}

fn bytes(s: &str) -> Option<u64> {
    let (n, suffix) = quantity(s)?;
    n.checked_mul(match suffix {
        "B" => 1,
        "KB" => 1000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        "TB" => 1_000_000_000_000,
        "KiB" => 1 << 10,
        "MiB" => 1 << 20,
        "GiB" => 1 << 30,
        "TiB" => 1 << 40,
        _ => return None,
    })
}

fn timestamp(s: &str) -> Option<Value> {
    if !s.is_ascii() || !matches!(s.as_bytes().get(10), Some(b'T' | b't')) {
        return None;
    }
    // Chrono truncates excess fraction digits and represents leap seconds with nanos >= 1e9.
    if let Some((_, fraction)) = s.split_once('.')
        && fraction
            .bytes()
            .take_while(u8::is_ascii_digit)
            .skip(9)
            .any(|b| b != b'0')
    {
        return None;
    }
    let t = chrono::DateTime::parse_from_rfc3339(s).ok()?;
    let nanos = t.timestamp_subsec_nanos();
    (nanos < 1_000_000_000).then(|| json!({"seconds": t.timestamp(), "nanos": nanos}))
}

fn zone(s: &str) -> Option<Value> {
    s.parse::<chrono_tz::Tz>().ok()?;
    Some(json!({"name": s}))
}

fn clock(s: &str) -> Option<Value> {
    if !matches!(s.len(), 5 | 8)
        || !s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 2 | 5) {
                b == b':'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return None;
    }
    let h: u32 = s[..2].parse().ok()?;
    let m: u32 = s[3..5].parse().ok()?;
    let sec = if s.len() == 8 {
        s[6..].parse::<u32>().ok()?
    } else {
        0
    };
    (h < 24 && m < 60 && sec < 60).then(|| json!({"seconds": h*3600 + m*60 + sec, "nanos":0}))
}

fn uuid(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn authority(s: &str) -> Option<&str> {
    let (_, rest) = s.split_once(':')?;
    rest.strip_prefix("//")?.split(['/', '?', '#']).next()
}

fn parse_url(s: &str) -> Option<Value> {
    let authority = authority(s)?;
    if authority.is_empty()
        || authority.ends_with(':')
        || authority.contains('@')
        || s.chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '\\')
        || s.match_indices('%').any(|(i, _)| {
            !s.as_bytes()
                .get(i + 1..i + 3)
                .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
        })
    {
        return None;
    }
    let u = url::Url::parse(s).ok()?;
    let host = url::Host::parse(u.host_str()?).ok()?.to_string();
    let port = u.port_or_known_default()?;
    let path = if u.path().is_empty() { "/" } else { u.path() };
    let mut value = json!({"scheme":u.scheme(),"host":host,"port":port,"path":path});
    if let Some(query) = u.query() {
        value["query"] = query.into();
    }
    if let Some(fragment) = u.fragment() {
        value["fragment"] = fragment.into();
    }
    Some(value)
}

struct Re2;

impl ast::Visitor for Re2 {
    type Output = ();
    type Err = ();
    fn finish(self) -> std::result::Result<(), ()> {
        Ok(())
    }

    fn visit_pre(&mut self, node: &Ast) -> std::result::Result<(), ()> {
        use ast::{Flag, FlagsItemKind, RepetitionKind, RepetitionRange};
        let flags = match node {
            Ast::Flags(f) => Some(&f.flags),
            Ast::Group(g) => g.flags(),
            Ast::Repetition(r) => {
                if matches!(&*r.ast, Ast::Repetition(_)) {
                    return Err(());
                }
                if let RepetitionKind::Range(range) = &r.op.kind {
                    let (RepetitionRange::Exactly(n)
                    | RepetitionRange::AtLeast(n)
                    | RepetitionRange::Bounded(_, n)) = range;
                    if *n > crate::limits::MAX_REGEX_REPETITIONS {
                        return Err(());
                    }
                }
                None
            }
            _ => None,
        };
        if flags.is_some_and(|f| {
            f.items.iter().any(|i| {
                matches!(
                    i.kind,
                    FlagsItemKind::Flag(Flag::Unicode | Flag::CRLF | Flag::IgnoreWhitespace)
                )
            })
        }) {
            return Err(());
        }
        Ok(())
    }
}

// This spelling is only for the syntax checker. IR keeps the original bytes;
// no host matcher runs. RE2 quoting and character classes have different
// escape alphabets, and Rust's nested class operators are literals in RE2.
fn re2_syntax(s: &str) -> Option<String> {
    use std::fmt::Write;
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    let mut class = false;
    while let Some(c) = chars.next() {
        if c == '\\' {
            let esc = chars.next()?;
            match esc {
                'Q' if !class => {
                    let rest = chars.as_str();
                    let (literal, tail) = rest.split_once("\\E").unwrap_or((rest, ""));
                    regex_syntax::escape_into(literal, &mut out);
                    chars = tail.chars();
                }
                'C' if !class => out.push('.'),
                '0'..='7' => {
                    let mut octal = esc.to_digit(8)?;
                    let mut count = 1;
                    while count < 3
                        && let Some(n) = chars.clone().next().and_then(|ch| ch.to_digit(8))
                    {
                        chars.next();
                        octal = octal * 8 + n;
                        count += 1;
                    }
                    if count == 1 && esc != '0' {
                        return None;
                    }
                    write!(out, "\\x{{{octal:x}}}").ok()?;
                }
                'b' | 'B' | 'A' | 'z' if !class => {
                    out.push('\\');
                    out.push(esc);
                }
                'x' => {
                    let raw = chars.as_str();
                    let (hex, tail) = if let Some(rest) = raw.strip_prefix('{') {
                        rest.split_once('}')?
                    } else {
                        raw.split_at_checked(2)?
                    };
                    if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return None;
                    }
                    let code = u32::from_str_radix(hex, 16).ok()?;
                    char::from_u32(code)?;
                    write!(out, "\\x{{{code:x}}}").ok()?;
                    chars = tail.chars();
                }
                'a' | 'f' | 't' | 'n' | 'r' | 'v' | 's' | 'S' | 'w' | 'W' | 'd' | 'D' | 'p'
                | 'P' => {
                    out.push('\\');
                    out.push(esc);
                }
                ch if ch.is_ascii() && !ch.is_ascii_alphanumeric() => {
                    write!(out, "\\x{{{:x}}}", ch as u32).ok()?;
                }
                _ => return None,
            }
        } else if c == '[' && !class {
            class = true;
            out.push('[');
            if chars.as_str().starts_with('^') {
                chars.next();
                out.push('^');
            }
            if chars.as_str().starts_with(']') {
                chars.next();
                out.push_str("\\]");
            }
        } else if class && c == '[' {
            // Bound lookahead for a class full of literal "[:"
            // prefixes. The longest POSIX name is six letters.
            if let Some(rest) = chars.as_str().strip_prefix(':')
                && let Some(len) = rest.as_bytes().windows(2).take(8).position(|p| p == b":]")
            {
                let name = &rest[..len];
                let tail = &rest[len + 2..];
                let bare = name.strip_prefix('^').unwrap_or(name);
                if !matches!(
                    bare,
                    "alnum"
                        | "alpha"
                        | "ascii"
                        | "blank"
                        | "cntrl"
                        | "digit"
                        | "graph"
                        | "lower"
                        | "print"
                        | "punct"
                        | "space"
                        | "upper"
                        | "word"
                        | "xdigit"
                ) {
                    return None;
                }
                write!(out, "[:{name}:]").ok()?;
                chars = tail.chars();
            } else {
                out.push_str("\\[");
            }
        } else {
            if class && matches!(c, '&' | '~') {
                out.push('\\');
            }
            if c == ']' {
                class = false;
            }
            out.push(c);
        }
    }
    Some(out)
}

fn pattern(name: &str, s: &str) -> bool {
    if name == "glob" {
        return glob::Pattern::new(s).is_ok();
    }
    let Some(s) = re2_syntax(s) else {
        return false;
    };
    let Ok(tree) = ast::parse::Parser::new().parse(&s) else {
        return false;
    };
    ast::visit(&tree, Re2).is_ok()
        && regex_syntax::hir::translate::Translator::new()
            .translate(&s, &tree)
            .is_ok()
}

fn canonical_url(v: &Value) -> Option<Value> {
    let mut s = format!(
        "{}://{}:{}{}",
        v["scheme"].as_str()?,
        v["host"].as_str()?,
        v["port"].as_u64()?,
        v["path"].as_str()?
    );
    for (key, sep) in [("query", '?'), ("fragment", '#')] {
        if let Some(part) = v.get(key) {
            s.push(sep);
            s.push_str(part.as_str()?);
        }
    }
    parse_url(&s)
}

fn offset(v: &Value) -> bool {
    v.as_object().is_some_and(|m| m.len() == 2)
        && v["seconds"].as_u64().is_some_and(|s| s < 86400)
        && v["nanos"].as_u64() == Some(0)
}

pub(crate) fn valid(name: &str, value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return false;
    };
    match (name, obj.len()) {
        ("duration" | "timestamp", 2) => {
            value["nanos"].as_u64().is_some_and(|n| n < 1_000_000_000)
                && if name == "duration" {
                    value["seconds"].as_u64().is_some()
                } else {
                    // Four-digit RFC 3339 years with offsets up to 23:59 in either direction.
                    value["seconds"]
                        .as_i64()
                        .is_some_and(|n| (-62_167_305_540..=253_402_387_139).contains(&n))
                }
        }
        ("time_zone", 1) => value["name"]
            .as_str()
            .is_some_and(|s| s.parse::<chrono_tz::Tz>().is_ok()),
        ("time_window", 3) => {
            valid("time_zone", &value["zone"]) && offset(&value["start"]) && offset(&value["end"])
        }
        ("uuid", 1) => value["uuid"]
            .as_str()
            .is_some_and(|s| uuid(s) && !s.bytes().any(|b| b.is_ascii_uppercase())),
        ("byte_size", 1) => value["bytes"].as_u64().is_some(),
        ("regex" | "glob", 1) => value["pattern"].as_str().is_some_and(|s| pattern(name, s)),
        ("url", 4..=6) => canonical_url(value).as_ref() == Some(value),
        _ => false,
    }
}
