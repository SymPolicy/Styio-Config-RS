use crate::{Result, Span};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind<'s> {
    Word(&'s str),
    Num(&'s str),
    Text(String),
    Sym(&'s str),
    Doc(bool, &'s str),
    End,
}
#[derive(Clone, Debug)]
pub struct Token<'s> {
    pub k: Kind<'s>,
    pub at: Span,
}

pub fn unexpected(at: Span) -> crate::Diagnostic {
    at.error("lex", "unexpected character in declaration")
}

pub fn lex(src: &str) -> Result<Vec<Token<'_>>> {
    let mut tokens = Vec::new();
    let mut errors = Vec::new();
    let (mut pos, mut line, mut col) = (0, 1, 1);
    while pos < src.len() {
        let s = &src[pos..];
        let at = Span {
            start: pos,
            end: pos + 1,
            line,
            column: col,
        };
        let c = s.chars().next().unwrap();
        let (n, k) = if c.is_whitespace() {
            (
                s.find(|c: char| !c.is_whitespace()).unwrap_or(s.len()),
                None,
            )
        } else if s.starts_with("//") {
            let n = s.find(['\r', '\n']).unwrap_or(s.len());
            (
                n,
                if s.starts_with("///") || s.starts_with("//!") {
                    let doc = &s[3..n];
                    Some(Kind::Doc(
                        s.starts_with("//!"),
                        doc.strip_prefix(' ').unwrap_or(doc),
                    ))
                } else {
                    None
                },
            )
        } else if let Some(tail) = s.strip_prefix("/*") {
            (
                tail.find("*/")
                    .ok_or_else(|| at.error("lex", "unterminated comment"))?
                    + 4,
                None,
            )
        } else if c == '"' {
            let mut text = String::new();
            let mut it = s[1..].char_indices();
            let n = loop {
                let Some((i, c)) = it.next() else {
                    return Err(at.error("syntax", "unterminated string"));
                };
                match c {
                    '"' => break i + 2,
                    '\\' => text.push(match it.next().map(|x| x.1) {
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some('r') => '\r',
                        Some('0') => '\0',
                        Some('"') => '"',
                        Some('\\') => '\\',
                        _ => return Err(at.error("lex", "invalid string escape")),
                    }),
                    '\n' | '\r' => return Err(at.error("syntax", "newline in string literal")),
                    _ => text.push(c),
                }
            };
            (n, Some(Kind::Text(text)))
        } else if c.is_ascii_alphabetic() || c == '_' {
            let n = s
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .unwrap_or(s.len());
            if n > crate::limits::MAX_IDENT_BYTES {
                return Err(at.error("size", "identifier too long"));
            }
            (n, Some(Kind::Word(&s[..n])))
        } else if c.is_ascii_digit() {
            let mut n = s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len());
            if s[n..].starts_with('.') && s.as_bytes().get(n + 1).is_some_and(u8::is_ascii_digit) {
                n += 1;
                n += s[n..].bytes().take_while(u8::is_ascii_digit).count();
            }
            if s[n..].starts_with(['e', 'E']) {
                n += 1;
                if s[n..].starts_with(['+', '-']) {
                    n += 1;
                }
                let digits = s[n..].bytes().take_while(u8::is_ascii_digit).count();
                if digits == 0 {
                    return Err(at.error("lex", "missing exponent"));
                }
                n += digits;
            }
            (n, Some(Kind::Num(&s[..n])))
        } else if let Some(op) = [
            ":=", "=>", "?=", "?|", "==", "!=", "<=", ">=", "&&", "||", "..", "<|",
        ]
        .into_iter()
        .find(|op| s.starts_with(op))
        {
            (op.len(), Some(Kind::Sym(op)))
        } else if "$@#.,:{}[]()?|+-*/%!<>=".contains(c) {
            (1, Some(Kind::Sym(&s[..1])))
        } else {
            errors.push(unexpected(Span {
                end: pos + c.len_utf8(),
                ..at
            }));
            (c.len_utf8(), None)
        };
        if let Some(k) = k {
            if tokens.len() >= crate::limits::MAX_TOKENS {
                return Err(at.error("size", "token limit exceeded"));
            }
            tokens.push(Token {
                k,
                at: Span { end: pos + n, ..at },
            });
        }
        for c in s[..n].chars() {
            if c == '\n' {
                line += 1;
                col = 1
            } else {
                col += 1
            }
        }
        pos += n;
    }
    crate::diagnostics(errors)?;
    tokens.push(Token {
        k: Kind::End,
        at: Span {
            start: pos,
            end: pos,
            line,
            column: col,
        },
    });
    Ok(tokens)
}
