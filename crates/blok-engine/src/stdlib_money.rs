//! Money for the `money/*` standard nodes: amounts are `i64` minor units (cents) of an ISO 4217
//! currency, never floats. Every operation is checked: a result that does not fit an `i64` is
//! `MoneyError::Overflow`, never a wrapped number or a panic. Intermediate products use `i128`.

use std::fmt::Write as _;

use blok_domain::BlokError;
use serde_json::Value;

use crate::stdlib::Call;

/// Why a money operation could not give an amount.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MoneyError {
    /// The result (or a step towards it) does not fit an `i64` of minor units.
    Overflow,
    /// A text or value is not an amount (the message says why).
    Invalid(String),
}

/// How a division that is not exact is rounded to a whole minor unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rounding {
    /// To the nearest, a tie to the even neighbour (banker's rounding).
    HalfEven,
    /// To the nearest, a tie away from zero (as taught at school: 2.5 to 3, -2.5 to -3).
    HalfUp,
    /// Towards zero (truncation: 2.9 to 2, -2.9 to -2).
    Down,
}

impl Rounding {
    /// The mode an input names (`half-even`, `half-up`, `down`).
    pub(crate) fn named(name: &str) -> Option<Self> {
        match name {
            "half-even" => Some(Self::HalfEven),
            "half-up" => Some(Self::HalfUp),
            "down" => Some(Self::Down),
            _ => None,
        }
    }
}

/// The schema of a `rounding` input.
pub(crate) fn rounding_schema(default: &str) -> Value {
    serde_json::json!({ "type": "string", "enum": ["half-even", "half-up", "down"], "default": default,
        "description": "half-even: ties to even; half-up: ties away from zero; down: towards zero." })
}

/// The schema of a `currency` input.
pub(crate) fn currency_schema() -> Value {
    serde_json::json!({ "type": "string", "pattern": "^[A-Z]{3}$", "description": "ISO 4217 code, like BRL." })
}

/// ISO 4217 codes and their minor-unit digits (the ones a payment is likely to see).
const CURRENCIES: &[(&str, u32)] = &[
    ("AED", 2),
    ("ARS", 2),
    ("AUD", 2),
    ("BGN", 2),
    ("BHD", 3),
    ("BOB", 2),
    ("BRL", 2),
    ("CAD", 2),
    ("CHF", 2),
    ("CLP", 0),
    ("CNY", 2),
    ("COP", 2),
    ("CRC", 2),
    ("CZK", 2),
    ("DKK", 2),
    ("DOP", 2),
    ("EGP", 2),
    ("EUR", 2),
    ("GBP", 2),
    ("GTQ", 2),
    ("HKD", 2),
    ("HUF", 2),
    ("IDR", 2),
    ("ILS", 2),
    ("INR", 2),
    ("IQD", 3),
    ("ISK", 0),
    ("JOD", 3),
    ("JPY", 0),
    ("KRW", 0),
    ("KWD", 3),
    ("LYD", 3),
    ("MXN", 2),
    ("MYR", 2),
    ("NGN", 2),
    ("NOK", 2),
    ("NZD", 2),
    ("OMR", 3),
    ("PEN", 2),
    ("PHP", 2),
    ("PLN", 2),
    ("PYG", 0),
    ("QAR", 2),
    ("RON", 2),
    ("RSD", 2),
    ("SAR", 2),
    ("SEK", 2),
    ("SGD", 2),
    ("THB", 2),
    ("TND", 3),
    ("TRY", 2),
    ("TWD", 2),
    ("UAH", 2),
    ("UGX", 0),
    ("USD", 2),
    ("UYU", 2),
    ("VND", 0),
    ("XAF", 0),
    ("XOF", 0),
    ("ZAR", 2),
];

/// The minor-unit digits of a currency (`BRL` 2, `JPY` 0, `KWD` 3), `None` for a code not known.
pub(crate) fn minor_digits(code: &str) -> Option<u32> {
    CURRENCIES
        .iter()
        .find(|(c, _)| *c == code)
        .map(|(_, digits)| *digits)
}

/// An amount the input gives at `key`: a JSON integer that fits `i64` (a whole float only up to
/// 2^53, where it is still exact).
pub(crate) fn amount_of(value: Option<&Value>) -> Option<i64> {
    let n = value?.as_number()?;
    if let Some(i) = n.as_i64() {
        return Some(i);
    }
    let f = n.as_f64()?;
    let exact = f.is_finite() && f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_992.0;
    #[allow(clippy::cast_possible_truncation)] // checked above: whole and within 2^53
    exact.then_some(f as i64)
}

/// `num / den` rounded by `mode`; `den` must be positive.
pub(crate) fn div_round(num: i128, den: i128, mode: Rounding) -> Result<i128, MoneyError> {
    if den <= 0 {
        return Err(MoneyError::Invalid(
            "division by a non-positive number".into(),
        ));
    }
    let q = num / den;
    let r = num % den;
    if r == 0 || mode == Rounding::Down {
        return Ok(q);
    }
    let twice = r
        .unsigned_abs()
        .checked_mul(2)
        .ok_or(MoneyError::Overflow)?;
    let den = den.unsigned_abs();
    let away = match mode {
        Rounding::HalfUp => twice >= den,
        Rounding::HalfEven => twice > den || (twice == den && q % 2 != 0),
        Rounding::Down => false,
    };
    if !away {
        return Ok(q);
    }
    let step = if num < 0 { -1 } else { 1 };
    q.checked_add(step).ok_or(MoneyError::Overflow)
}

/// An `i128` back to an `i64` amount, or `Overflow`.
pub(crate) fn fit(value: i128) -> Result<i64, MoneyError> {
    i64::try_from(value).map_err(|_| MoneyError::Overflow)
}

/// `10^n` as `i128`, or `Overflow`.
pub(crate) fn pow10(n: u32) -> Result<i128, MoneyError> {
    10_i128.checked_pow(n).ok_or(MoneyError::Overflow)
}

/// A positive decimal text (`"5.4321"`, `"100"`) as `(digits, scale)`: `5.4321` is
/// `(54321, 4)`. At most 18 decimals and 30 digits.
pub(crate) fn decimal(text: &str) -> Result<(i128, u32), MoneyError> {
    let bad = || MoneyError::Invalid(format!("\"{text}\" is not a decimal number like 5.4321"));
    let t = text.trim();
    let (whole, frac) = t.split_once('.').unwrap_or((t, ""));
    let digits_only = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if whole.is_empty()
        || !digits_only(whole)
        || !digits_only(frac)
        || (t.contains('.') && frac.is_empty())
    {
        return Err(bad());
    }
    if frac.len() > 18 || whole.len() + frac.len() > 30 {
        return Err(bad());
    }
    let mut value: i128 = 0;
    for b in whole.bytes().chain(frac.bytes()) {
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(i128::from(b - b'0')))
            .ok_or_else(bad)?;
    }
    let scale = u32::try_from(frac.len()).map_err(|_| bad())?;
    Ok((value, scale))
}

/// `amount` split by `weights` (each `>= 0`, at least one positive) so the parts add up to
/// `amount` exactly: each part is its truncated share, and the cents left over go one each to
/// the first parts whose share was not whole (so every part is its exact share rounded down or
/// up, and a zero weight gets nothing). A negative amount splits as its opposite, negated.
pub(crate) fn allocate(amount: i64, weights: &[i128]) -> Result<Vec<i64>, MoneyError> {
    if weights.iter().any(|w| *w < 0) {
        return Err(MoneyError::Invalid("a weight is negative".into()));
    }
    let total = weights
        .iter()
        .try_fold(0_i128, |acc, w| acc.checked_add(*w))
        .ok_or(MoneyError::Overflow)?;
    if total == 0 {
        return Err(MoneyError::Invalid("every weight is zero".into()));
    }
    let whole = i128::from(amount).abs();
    let mut parts = Vec::with_capacity(weights.len());
    let mut given: i128 = 0;
    for w in weights {
        let exact = whole.checked_mul(*w).ok_or(MoneyError::Overflow)?;
        given += exact / total;
        parts.push((exact / total, exact % total != 0));
    }
    let mut left = whole - given;
    for (part, cut) in &mut parts {
        if left == 0 {
            break;
        }
        if *cut {
            *part += 1;
            left -= 1;
        }
    }
    let sign = if amount < 0 { -1 } else { 1 };
    parts.into_iter().map(|(p, _)| fit(p * sign)).collect()
}
/// How a locale writes an amount.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Locale {
    pub(crate) group: char,
    pub(crate) decimal: char,
    /// The symbol goes after the number (`1.234,56 €`).
    pub(crate) suffix: bool,
    /// A space between the symbol and the number.
    pub(crate) space: bool,
    /// Currencies whose bare `$`-style symbol is local here (else `US$`, `CA$`...).
    pub(crate) home: &'static str,
}

/// The locales `money/format@1` and `money/parse@1` know.
pub(crate) const LOCALES: &[&str] = &[
    "pt-BR", "pt-PT", "en-US", "en-GB", "en-CA", "en-AU", "es-ES", "es-MX", "es-AR", "es-CL",
    "es-CO", "de-DE", "de-AT", "fr-FR", "it-IT", "nl-NL", "ja-JP",
];

/// The writing rules of a locale in `LOCALES`.
pub(crate) fn locale(tag: &str) -> Option<Locale> {
    let l = |group, decimal, suffix, space, home| Locale {
        group,
        decimal,
        suffix,
        space,
        home,
    };
    Some(match tag {
        "pt-BR" => l('.', ',', false, true, "BRL"),
        "en-US" => l(',', '.', false, false, "USD"),
        "en-GB" => l(',', '.', false, false, "GBP"),
        "en-CA" => l(',', '.', false, false, "CAD"),
        "en-AU" => l(',', '.', false, false, "AUD"),
        "es-MX" => l(',', '.', false, false, "MXN"),
        "es-AR" => l('.', ',', false, true, "ARS"),
        "es-CL" => l('.', ',', false, false, "CLP"),
        "es-CO" => l('.', ',', false, true, "COP"),
        "ja-JP" => l(',', '.', false, false, "JPY"),
        "nl-NL" => l('.', ',', false, true, "EUR"),
        "pt-PT" | "es-ES" | "de-DE" | "de-AT" | "it-IT" => l('.', ',', true, true, "EUR"),
        "fr-FR" => l(' ', ',', true, true, "EUR"),
        _ => return None,
    })
}

/// The symbol of a currency as written where `home` is the local currency.
pub(crate) fn symbol(code: &str, home: &str) -> String {
    let dollar = |prefix: &str| {
        if code == home {
            "$".to_owned()
        } else {
            format!("{prefix}$")
        }
    };
    match code {
        "BRL" => "R$".to_owned(),
        "EUR" => "€".to_owned(),
        "GBP" => "£".to_owned(),
        "JPY" => "¥".to_owned(),
        "KRW" => "₩".to_owned(),
        "INR" => "₹".to_owned(),
        "USD" => dollar("US"),
        "CAD" => dollar("CA"),
        "AUD" => dollar("A"),
        "MXN" => dollar("MX"),
        "ARS" | "CLP" | "COP" | "UYU" if code == home => "$".to_owned(),
        _ => code.to_owned(),
    }
}

/// Every way a text may name `code` (its code and its symbols), longest first.
pub(crate) fn names_of(code: &str) -> Vec<String> {
    let mut names = vec![code.to_owned(), symbol(code, code), symbol(code, "")];
    names.sort_by_key(|n| std::cmp::Reverse(n.chars().count()));
    names.dedup();
    names
}

/// The digits of `minor` minor units as a plain decimal (`123456`, 2 digits: `1234.56`),
/// grouped every 3 integer digits with `group` when given, the decimal mark `decimal`.
pub(crate) fn digits(minor: u128, places: u32, group: Option<char>, decimal: char) -> String {
    let raw = minor.to_string();
    let places = usize::try_from(places).unwrap_or(0);
    let raw = format!("{raw:0>width$}", width = places + 1);
    let (whole, frac) = raw.split_at(raw.len() - places);
    let mut out = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0
            && (whole.len() - i) % 3 == 0
            && let Some(g) = group
        {
            out.push(g);
        }
        out.push(c);
    }
    if !frac.is_empty() {
        let _ = write!(out, "{decimal}{frac}");
    }
    out
}

/// The spaces a written amount may group digits with (plain, no-break, narrow no-break).
const SPACES: [char; 3] = [' ', '\u{a0}', '\u{202f}'];

/// How `money/format@1` names the currency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Display {
    Symbol,
    Code,
    None,
}

/// `amount` minor units of `code` written as `loc` writes money: `-R$ 1.234,56`,
/// `-$1,234.56`, `-1.234,56 €`. Spaces are plain U+0020.
pub(crate) fn format(
    amount: i64,
    code: &str,
    places: u32,
    loc: Locale,
    display: Display,
) -> String {
    let number = digits(
        u128::from(amount.unsigned_abs()),
        places,
        Some(loc.group),
        loc.decimal,
    );
    let sign = if amount < 0 { "-" } else { "" };
    let (name, space) = match display {
        Display::None => return format!("{sign}{number}"),
        Display::Code => (code.to_owned(), true),
        Display::Symbol => (symbol(code, loc.home), loc.space),
    };
    let gap = if space { " " } else { "" };
    if loc.suffix {
        format!("{sign}{number}{gap}{name}")
    } else {
        format!("{sign}{name}{gap}{number}")
    }
}

/// A written amount of `code` (`R$ 1.234,56`, `-1,234.56`, `(10.00)`, `1.234,5 €`) as minor
/// units, without floats. With a locale its decimal mark is the one it uses; without one, the
/// last of `.`/`,` is the decimal mark when both appear, a mark that repeats groups, and a single
/// mark followed by exactly 3 digits (`1.234`) is ambiguous and refused.
pub(crate) fn parse(
    text: &str,
    code: &str,
    places: u32,
    loc: Option<Locale>,
) -> Result<i64, MoneyError> {
    let bad =
        |why: &str| MoneyError::Invalid(format!("\"{text}\" is not an amount of {code}: {why}"));
    let (negative, number) =
        strip_sign_and_name(text, code).ok_or_else(|| bad("unexpected characters"))?;
    let (decimal, group) = marks(number, loc).map_err(&bad)?;
    let (whole, frac) = match decimal {
        Some(mark) => number.split_once(mark).unwrap_or((number, "")),
        None => (number, ""),
    };
    let digits_only = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if decimal.is_some_and(|m| number.contains(m)) && !digits_only(frac) {
        return Err(bad("the decimals are not digits"));
    }
    let whole = ungroup(whole, group).ok_or_else(|| bad("the digit groups are wrong"))?;
    let places = usize::try_from(places).unwrap_or(0);
    if frac.len() > places && frac.bytes().skip(places).any(|b| b != b'0') {
        return Err(bad("more decimals than the currency has"));
    }
    let mut value: i128 = 0;
    let frac = frac.bytes().chain(std::iter::repeat(b'0')).take(places);
    for b in whole.bytes().chain(frac) {
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(i128::from(b - b'0')))
            .ok_or(MoneyError::Overflow)?;
    }
    fit(if negative { -value } else { value })
}

/// The text without its sign (`-`, `+`, `−`, a trailing `-` or parentheses) and currency name.
fn strip_sign_and_name<'a>(text: &'a str, code: &str) -> Option<(bool, &'a str)> {
    let mut s = text.trim_matches(|c: char| c.is_whitespace());
    let mut sign: Option<bool> = None;
    if let Some(inner) = s.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        s = inner;
        sign = Some(true);
    }
    let aliases = names_of(code);
    let mut named = false;
    loop {
        s = s.trim_matches(|c: char| c.is_whitespace());
        if sign.is_none() {
            if let Some(r) = s
                .strip_prefix(['-', '\u{2212}'])
                .or_else(|| s.strip_suffix('-'))
            {
                (s, sign) = (r, Some(true));
                continue;
            }
            if let Some(r) = s.strip_prefix('+') {
                (s, sign) = (r, Some(false));
                continue;
            }
        }
        if !named {
            let cut = aliases.iter().find_map(|n| {
                s.strip_prefix(n.as_str())
                    .or_else(|| s.strip_suffix(n.as_str()))
            });
            if let Some(r) = cut {
                (s, named) = (r, true);
                continue;
            }
        }
        break;
    }
    let ok = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '\'') || SPACES.contains(&c));
    ok.then_some((sign == Some(true), s))
}

/// The decimal mark and the group mark of a number.
fn marks(number: &str, loc: Option<Locale>) -> Result<(Option<char>, Option<char>), &'static str> {
    if let Some(loc) = loc {
        let other = if loc.decimal == ',' { '.' } else { ',' };
        if loc.group != other && number.contains(other) {
            return Err("a mark this locale does not use");
        }
        if number.matches(loc.decimal).count() > 1 {
            return Err("more than one decimal mark");
        }
        return Ok((Some(loc.decimal), Some(loc.group)));
    }
    let last_dot = number.rfind('.');
    let last_comma = number.rfind(',');
    match (last_dot, last_comma) {
        (Some(d), Some(c)) if d > c => Ok((Some('.'), Some(','))),
        (Some(_), Some(_)) => Ok((Some(','), Some('.'))),
        (Some(at), None) => single(number, '.', ',', at),
        (None, Some(at)) => single(number, ',', '.', at),
        (None, None) => Ok((None, None)),
    }
}

/// A number with one kind of mark and no locale: a group when it repeats, else the decimal
/// mark, unless exactly 3 digits follow it (`1.234` could be either).
fn single(
    number: &str,
    mark: char,
    other: char,
    at: usize,
) -> Result<(Option<char>, Option<char>), &'static str> {
    if number.matches(mark).count() > 1 {
        return Ok((Some(other), Some(mark)));
    }
    let after = number.get(at + 1..).unwrap_or_default();
    if after.len() == 3 && after.bytes().all(|b| b.is_ascii_digit()) {
        return Err("ambiguous without a locale (1.234 is 1234 or 1.234?)");
    }
    Ok((Some(mark), None))
}

/// The integer digits of `whole` without their group marks (`group`, `'` or a space), checked:
/// 1 to 3 digits, then groups of exactly 3. `""` stays `""` only as `0`.
fn ungroup(whole: &str, group: Option<char>) -> Option<String> {
    let is_group = |c: char| Some(c) == group || c == '\'' || SPACES.contains(&c);
    if whole.is_empty() {
        return Some("0".to_owned());
    }
    let chunks: Vec<&str> = whole.split(is_group).collect();
    let ok = chunks.iter().enumerate().all(|(i, chunk)| {
        let len_ok = if i == 0 {
            (1..=3).contains(&chunk.len()) || chunks.len() == 1
        } else {
            chunk.len() == 3
        };
        len_ok && !chunk.is_empty() && chunk.bytes().all(|b| b.is_ascii_digit())
    });
    ok.then(|| chunks.concat())
}

/// The node error of a money error: `overflow` or `invalid` (the code the node uses for a bad
/// value, like `invalid_amount`).
pub(crate) fn fail(call: &Call<'_>, err: MoneyError, invalid: &str) -> BlokError {
    match err {
        MoneyError::Overflow => call.fail(
            "overflow",
            "The result does not fit a 64-bit integer of minor units.",
        ),
        MoneyError::Invalid(why) => call.fail(invalid, why),
    }
}

/// The currency the input names at `key` and its minor-unit digits; `unknown_currency` else.
pub(crate) fn currency_in<'a>(
    input: &'a Value,
    key: &str,
    call: &Call<'_>,
) -> Result<(&'a str, u32), BlokError> {
    let code = input.get(key).and_then(Value::as_str).unwrap_or_default();
    minor_digits(code).map(|d| (code, d)).ok_or_else(|| {
        call.fail(
            "unknown_currency",
            format!("\"{code}\" is not an ISO 4217 currency this node knows."),
        )
    })
}

/// The amount the input gives at `key`; `invalid_amount` when it is not an `i64` integer.
pub(crate) fn amount_in(input: &Value, key: &str, call: &Call<'_>) -> Result<i64, BlokError> {
    amount_of(input.get(key)).ok_or_else(|| {
        call.fail(
            "invalid_amount",
            format!("{key} must be an integer of minor units (cents) within 64 bits."),
        )
    })
}

/// The input's `rounding` mode (`default` when it names none).
pub(crate) fn rounding_in(input: &Value, default: Rounding) -> Rounding {
    input
        .get("rounding")
        .and_then(Value::as_str)
        .and_then(Rounding::named)
        .unwrap_or(default)
}

#[cfg(test)]
#[path = "stdlib_money_tests.rs"]
mod tests;
