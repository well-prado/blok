//! Tokens of PromQL.

use crate::Error;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Tok {
    Ident(String),
    Number(f64),
    Duration(i64),
    Str(String),
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Colon,
    At,
    Assign,
    EqEq,
    Neq,
    ReMatch,
    ReNoMatch,
    Lt,
    Le,
    Gt,
    Ge,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Eof,
}

/// Parses a Prometheus duration (`1h30m`, `90s`, `500ms`) into milliseconds.
pub fn parse_duration(text: &str) -> Result<i64, Error> {
    const UNITS: [(&str, i64); 7] = [
        ("y", 365 * 86_400_000),
        ("w", 7 * 86_400_000),
        ("d", 86_400_000),
        ("h", 3_600_000),
        ("m", 60_000),
        ("s", 1_000),
        ("ms", 1),
    ];
    let bad = || Error::Parse(format!("not a valid duration string: {text:?}"));
    let bytes = text.as_bytes();
    let (mut i, mut total, mut last_unit) = (0usize, 0i64, None::<usize>);
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        let n: i64 = text
            .get(start..i)
            .and_then(|s| s.parse().ok())
            .ok_or_else(bad)?;
        let unit_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        let unit = text.get(unit_start..i).ok_or_else(bad)?;
        let idx = UNITS.iter().position(|(u, _)| *u == unit).ok_or_else(bad)?;
        if last_unit.is_some_and(|l| idx <= l) {
            return Err(bad());
        }
        last_unit = Some(idx);
        total = n
            .checked_mul(UNITS[idx].1)
            .and_then(|v| total.checked_add(v))
            .ok_or_else(bad)?;
    }
    if last_unit.is_none() {
        return Err(bad());
    }
    Ok(total)
}

pub(crate) fn lex(input: &str) -> Result<Vec<Tok>, Error> {
    let chars: Vec<char> = input.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c == '#' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c.is_ascii_digit()
            || (c == '.' && chars.get(i + 1).is_some_and(char::is_ascii_digit))
        {
            let (tok, next) = lex_number(&chars, i)?;
            toks.push(tok);
            i = next;
        } else if c.is_ascii_alphabetic() || c == '_' || c == ':' && !is_subquery_colon(&toks) {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '_' || chars[i] == ':')
            {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            toks.push(match word.to_ascii_lowercase().as_str() {
                "inf" => Tok::Number(f64::INFINITY),
                "nan" => Tok::Number(f64::NAN),
                _ => Tok::Ident(word),
            });
        } else if c == '"' || c == '\'' || c == '`' {
            let (s, next) = lex_string(&chars, i)?;
            toks.push(Tok::Str(s));
            i = next;
        } else {
            let (tok, len) = lex_symbol(c, chars.get(i + 1).copied()).ok_or_else(|| {
                Error::Parse(format!("unexpected character {c:?} at position {i}"))
            })?;
            toks.push(tok);
            i += len;
        }
    }
    toks.push(Tok::Eof);
    Ok(toks)
}

/// A `:` right after a duration inside brackets is a subquery's, not part of a name.
fn is_subquery_colon(toks: &[Tok]) -> bool {
    matches!(toks.last(), Some(Tok::Duration(_)))
}

fn lex_symbol(c: char, next: Option<char>) -> Option<(Tok, usize)> {
    let two = match (c, next) {
        ('=', Some('=')) => Some(Tok::EqEq),
        ('=', Some('~')) => Some(Tok::ReMatch),
        ('!', Some('=')) => Some(Tok::Neq),
        ('!', Some('~')) => Some(Tok::ReNoMatch),
        ('<', Some('=')) => Some(Tok::Le),
        ('>', Some('=')) => Some(Tok::Ge),
        _ => None,
    };
    if let Some(t) = two {
        return Some((t, 2));
    }
    let one = match c {
        '{' => Tok::LBrace,
        '}' => Tok::RBrace,
        '(' => Tok::LParen,
        ')' => Tok::RParen,
        '[' => Tok::LBracket,
        ']' => Tok::RBracket,
        ',' => Tok::Comma,
        ':' => Tok::Colon,
        '@' => Tok::At,
        '=' => Tok::Assign,
        '<' => Tok::Lt,
        '>' => Tok::Gt,
        '+' => Tok::Add,
        '-' => Tok::Sub,
        '*' => Tok::Mul,
        '/' => Tok::Div,
        '%' => Tok::Mod,
        '^' => Tok::Pow,
        _ => return None,
    };
    Some((one, 1))
}

fn lex_number(chars: &[char], start: usize) -> Result<(Tok, usize), Error> {
    let mut i = start;
    let text = |a: usize, b: usize| chars[a..b].iter().collect::<String>();
    if chars[i] == '0' && matches!(chars.get(i + 1), Some('x' | 'X')) {
        i += 2;
        while i < chars.len() && chars[i].is_ascii_hexdigit() {
            i += 1;
        }
        let digits = text(start + 2, i);
        let n = u64::from_str_radix(&digits, 16)
            .map_err(|_| Error::Parse(format!("bad number {:?}", text(start, i))))?;
        #[allow(clippy::cast_precision_loss)]
        return Ok((Tok::Number(n as f64), i));
    }
    while i < chars.len() && chars[i].is_ascii_digit() {
        i += 1;
    }
    // A duration: digits directly followed by a unit, possibly repeated (`1h30m`).
    if i < chars.len() && "smhdwy".contains(chars[i]) {
        while i < chars.len() && (chars[i].is_ascii_digit() || "smhdwy".contains(chars[i])) {
            i += 1;
        }
        return Ok((Tok::Duration(parse_duration(&text(start, i))?), i));
    }
    if i < chars.len() && chars[i] == '.' {
        i += 1;
        while i < chars.len() && chars[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i < chars.len() && matches!(chars[i], 'e' | 'E') {
        let mut j = i + 1;
        if j < chars.len() && matches!(chars[j], '+' | '-') {
            j += 1;
        }
        if j < chars.len() && chars[j].is_ascii_digit() {
            i = j;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
        }
    }
    let s = text(start, i);
    if i < chars.len() && (chars[i].is_ascii_alphabetic() || chars[i] == '_') {
        return Err(Error::Parse(format!(
            "bad number or duration syntax: {s:?}"
        )));
    }
    let n = s
        .parse::<f64>()
        .map_err(|_| Error::Parse(format!("bad number {s:?}")))?;
    Ok((Tok::Number(n), i))
}

fn lex_string(chars: &[char], start: usize) -> Result<(String, usize), Error> {
    let quote = chars[start];
    let mut out = String::new();
    let mut i = start + 1;
    while i < chars.len() {
        let c = chars[i];
        if c == quote {
            return Ok((out, i + 1));
        }
        if c == '\\' && quote != '`' {
            let e = chars
                .get(i + 1)
                .ok_or_else(|| Error::Parse("unterminated escape in string".into()))?;
            out.push(match e {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                'a' => '\u{7}',
                'b' => '\u{8}',
                'f' => '\u{c}',
                'v' => '\u{b}',
                '\\' | '"' | '\'' => *e,
                other => {
                    // As Prometheus: a regex escape is written doubled (`"\\d+"`).
                    return Err(Error::Parse(format!("unknown escape sequence {other:?}")));
                }
            });
            i += 2;
            continue;
        }
        if c == '\n' && quote != '`' {
            return Err(Error::Parse("unterminated quoted string".into()));
        }
        out.push(c);
        i += 1;
    }
    Err(Error::Parse("unterminated quoted string".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("5m").unwrap(), 300_000);
        assert_eq!(parse_duration("1h30m").unwrap(), 5_400_000);
        assert_eq!(parse_duration("500ms").unwrap(), 500);
        assert!(parse_duration("30m1h").is_err());
        assert!(parse_duration("5").is_err());
        assert!(parse_duration("5x").is_err());
    }

    #[test]
    fn numbers_and_durations() {
        let t = lex("1.5e3 0x10 5m .5 Inf").unwrap();
        assert_eq!(t[0], Tok::Number(1500.0));
        assert_eq!(t[1], Tok::Number(16.0));
        assert_eq!(t[2], Tok::Duration(300_000));
        assert_eq!(t[3], Tok::Number(0.5));
        assert_eq!(t[4], Tok::Number(f64::INFINITY));
    }

    #[test]
    fn strings_and_escapes() {
        assert!(lex(r#"a{b=~"x\d"}"#).is_err());
        let t = lex(r#"a{b=~"x\\.y\\d", c='q\'', d=`raw\n`}"#).unwrap();
        assert!(t.contains(&Tok::Str(r"x\.y\d".into())));
        assert!(t.contains(&Tok::Str("q'".into())));
        assert!(t.contains(&Tok::Str(r"raw\n".into())));
    }
}
