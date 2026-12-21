//! Numbers as Prometheus' templates print them: Go's `%v` and `%.4g`, and the humanize functions.

use std::fmt::Write as _;

/// Decimal digits of a float (no trailing zeros, at least one) and the decimal point's position:
/// `digits = "15"`, `dp = 2` is 15; `dp = 0` is 0.15.
struct Digits {
    digits: String,
    dp: i32,
}

/// Digits of `|v|`, shortest (`None`) or rounded to `precision` significant digits.
fn digits_of(v: f64, precision: Option<usize>) -> Digits {
    let text = match precision {
        Some(p) => format!("{:.*e}", p.saturating_sub(1), v.abs()),
        None => format!("{:e}", v.abs()),
    };
    let (mantissa, exp) = text.split_once('e').unwrap_or((text.as_str(), "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let mut digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
    }
    Digits {
        digits,
        dp: exp + 1,
    }
}

/// Go's `%g` (`precision` given) or `%v` (`None`) of a float64.
fn format_g(v: f64, precision: Option<usize>) -> String {
    if v.is_nan() {
        return "NaN".to_owned();
    }
    if v.is_infinite() {
        return if v > 0.0 { "+Inf" } else { "-Inf" }.to_owned();
    }
    let sign = if v.is_sign_negative() && v != 0.0 {
        "-"
    } else {
        ""
    };
    if v == 0.0 {
        return "0".to_owned();
    }
    let d = digits_of(v, precision);
    let nd = i32::try_from(d.digits.len()).unwrap_or(i32::MAX);
    let mut prec = precision.map_or(nd, |p| i32::try_from(p).unwrap_or(i32::MAX));
    let mut eprec = prec;
    if eprec > nd && nd >= d.dp {
        eprec = nd;
    }
    if precision.is_none() {
        eprec = 6;
    }
    let exp = d.dp - 1;
    if exp < -4 || exp >= eprec {
        prec = prec.min(nd);
        return format!("{sign}{}", fmt_e(&d, prec - 1));
    }
    if prec > d.dp {
        prec = nd;
    }
    format!("{sign}{}", fmt_f(&d, (prec - d.dp).max(0)))
}

fn digit_at(d: &Digits, i: i32) -> char {
    usize::try_from(i)
        .ok()
        .and_then(|i| d.digits.as_bytes().get(i))
        .map_or('0', |b| char::from(*b))
}

fn fmt_e(d: &Digits, decimals: i32) -> String {
    let mut out = String::new();
    out.push(digit_at(d, 0));
    if decimals > 0 {
        out.push('.');
        for i in 1..=decimals {
            out.push(digit_at(d, i));
        }
    }
    let exp = d.dp - 1;
    let sign = if exp < 0 { '-' } else { '+' };
    let _ = write!(out, "e{sign}{:02}", exp.abs());
    out
}

fn fmt_f(d: &Digits, decimals: i32) -> String {
    let mut out = String::new();
    if d.dp > 0 {
        for i in 0..d.dp {
            out.push(digit_at(d, i));
        }
    } else {
        out.push('0');
    }
    if decimals > 0 {
        out.push('.');
        for i in 0..decimals {
            out.push(digit_at(d, d.dp + i));
        }
    }
    out
}

/// Go's `%v` of a float64 (`{{ $value }}`).
pub fn go_float(v: f64) -> String {
    format_g(v, None)
}

/// Go's `%.4g`.
pub fn g4(v: f64) -> String {
    format_g(v, Some(4))
}

/// `humanize`: SI prefixes, 4 significant digits (`1.234k`, `12.5m`).
pub fn humanize(v: f64) -> String {
    if v == 0.0 || !v.is_finite() {
        return g4(v);
    }
    let mut v = v;
    if v.abs() >= 1.0 {
        let mut prefix = "";
        for p in ["k", "M", "G", "T", "P", "E", "Z", "Y"] {
            if v.abs() < 1000.0 {
                break;
            }
            prefix = p;
            v /= 1000.0;
        }
        return format!("{}{prefix}", g4(v));
    }
    let mut prefix = "";
    for p in ["m", "u", "n", "p", "f", "a", "z", "y"] {
        if v.abs() >= 1.0 {
            break;
        }
        prefix = p;
        v *= 1000.0;
    }
    format!("{}{prefix}", g4(v))
}

/// `humanize1024`: binary prefixes (`1.5Ki`).
pub fn humanize_1024(v: f64) -> String {
    if v.abs() <= 1.0 || !v.is_finite() {
        return g4(v);
    }
    let mut v = v;
    let mut prefix = "";
    for p in ["ki", "Mi", "Gi", "Ti", "Pi", "Ei", "Zi", "Yi"] {
        if v.abs() < 1024.0 {
            break;
        }
        prefix = p;
        v /= 1024.0;
    }
    format!("{}{prefix}", g4(v))
}

/// `humanizePercentage`: a ratio as a percentage (`0.0234` is `2.34%`).
pub fn humanize_percentage(v: f64) -> String {
    format!("{}%", g4(v * 100.0))
}

/// `humanizeDuration`: seconds as `1d 2h 3m 4s`, or `1.5s`, `250ms` under a minute.
pub fn humanize_duration(v: f64) -> String {
    if v == 0.0 || !v.is_finite() {
        return format!("{}s", g4(v));
    }
    if v.abs() >= 1.0 {
        let sign = if v < 0.0 { "-" } else { "" };
        let v = v.abs();
        #[allow(clippy::cast_possible_truncation)]
        let whole = v.trunc() as i64;
        let (days, hours) = (whole / 86_400, (whole / 3_600) % 24);
        let (minutes, seconds) = ((whole / 60) % 60, whole % 60);
        if days != 0 {
            return format!("{sign}{days}d {hours}h {minutes}m {seconds}s");
        }
        if hours != 0 {
            return format!("{sign}{hours}h {minutes}m {seconds}s");
        }
        if minutes != 0 {
            return format!("{sign}{minutes}m {seconds}s");
        }
        return format!("{sign}{}s", g4(v));
    }
    let mut v = v;
    let mut prefix = "";
    for p in ["m", "u", "n", "p", "f", "a", "z", "y"] {
        if v.abs() >= 1.0 {
            break;
        }
        prefix = p;
        v *= 1000.0;
    }
    format!("{}{prefix}s", g4(v))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prints_floats_like_go() {
        assert_eq!(go_float(3.0), "3");
        assert_eq!(go_float(0.05), "0.05");
        assert_eq!(go_float(1e6), "1e+06");
        assert_eq!(go_float(123_456.0), "123456");
        assert_eq!(go_float(1_234_567.0), "1.234567e+06");
        assert_eq!(go_float(0.000_01), "1e-05");
        assert_eq!(go_float(-2.5), "-2.5");
        assert_eq!(go_float(f64::NAN), "NaN");
        assert_eq!(g4(1.5), "1.5");
        assert_eq!(g4(1234.5), "1234");
        assert_eq!(g4(12345.0), "1.234e+04");
        assert_eq!(g4(9999.5), "1e+04");
        assert_eq!(g4(0.000_123_45), "0.0001234");
    }

    #[test]
    fn humanizes_like_prometheus() {
        assert_eq!(humanize(1234.0), "1.234k");
        assert_eq!(humanize(2_500_000.0), "2.5M");
        assert_eq!(humanize(0.0125), "12.5m");
        assert_eq!(humanize(0.0), "0");
        assert_eq!(humanize(42.0), "42");
        assert_eq!(humanize_1024(1536.0), "1.5ki");
        assert_eq!(humanize_percentage(0.0234), "2.34%");
        assert_eq!(humanize_duration(90_061.0), "1d 1h 1m 1s");
        assert_eq!(humanize_duration(3_725.0), "1h 2m 5s");
        assert_eq!(humanize_duration(65.0), "1m 5s");
        assert_eq!(humanize_duration(1.5), "1.5s");
        assert_eq!(humanize_duration(0.25), "250ms");
    }
}
