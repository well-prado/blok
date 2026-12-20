#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;

/// A deterministic xorshift generator, so a failing input repeats.
struct Gen(u64);

impl Gen {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// An amount that is often near a boundary.
    fn amount(&mut self) -> i64 {
        #[allow(clippy::cast_possible_wrap)]
        match self.below(6) {
            0 => i64::MAX - self.below(1000) as i64,
            1 => i64::MIN + self.below(1000) as i64,
            2 => self.below(100) as i64 - 50,
            3 => self.below(10_000_000) as i64,
            _ => self.next() as i64,
        }
    }
}

fn br() -> Locale {
    locale("pt-BR").unwrap()
}

#[test]
fn rounding_modes_on_ties_and_signs() {
    let cases = [
        // (num, den, half-even, half-up, down)
        (25, 10, 2, 3, 2),
        (35, 10, 4, 4, 3),
        (-25, 10, -2, -3, -2),
        (-35, 10, -4, -4, -3),
        (24, 10, 2, 2, 2),
        (26, 10, 3, 3, 2),
        (-26, 10, -3, -3, -2),
        (5, 10, 0, 1, 0),
        (-5, 10, 0, -1, 0),
        (15, 10, 2, 2, 1),
        (1, 3, 0, 0, 0),
        (2, 3, 1, 1, 0),
        (-2, 3, -1, -1, 0),
        (100, 10, 10, 10, 10),
    ];
    for (num, den, even, up, down) in cases {
        assert_eq!(
            div_round(num, den, Rounding::HalfEven),
            Ok(even),
            "{num}/{den} even"
        );
        assert_eq!(
            div_round(num, den, Rounding::HalfUp),
            Ok(up),
            "{num}/{den} up"
        );
        assert_eq!(
            div_round(num, den, Rounding::Down),
            Ok(down),
            "{num}/{den} down"
        );
    }
    assert!(div_round(1, 0, Rounding::Down).is_err());
    assert_eq!(div_round(i128::MAX, 1, Rounding::HalfUp), Ok(i128::MAX));
}

#[test]
fn rounding_is_within_half_a_unit_on_many_inputs() {
    let mut g = Gen(0x9E37_79B9_7F4A_7C15);
    for _ in 0..20_000 {
        let num = i128::from(g.amount()) * i128::from(g.amount() % 1_000_000);
        let den = i128::from(g.below(1_000_000) + 1);
        for mode in [Rounding::HalfEven, Rounding::HalfUp, Rounding::Down] {
            let q = div_round(num, den, mode).unwrap();
            let err = (q * den - num).abs();
            if mode == Rounding::Down {
                assert!(err < den && (q * den).abs() <= num.abs(), "{num}/{den}");
            } else {
                assert!(2 * err <= den, "{num}/{den} {mode:?} gave {q}");
            }
        }
    }
}

#[test]
fn allocation_never_loses_or_makes_a_cent() {
    let mut g = Gen(42);
    for round in 0..20_000 {
        let amount = g.amount();
        let n = usize::try_from(g.below(12) + 1).unwrap();
        let weights: Vec<i128> = (0..n)
            .map(|_| match g.below(4) {
                0 => 0,
                1 => i128::from(g.next() >> 1),
                _ => i128::from(g.below(1000)),
            })
            .collect();
        let Ok(parts) = allocate(amount, &weights) else {
            assert!(
                weights.iter().all(|w| *w == 0),
                "round {round}: {weights:?}"
            );
            continue;
        };
        let sum: i128 = parts.iter().map(|p| i128::from(*p)).sum();
        assert_eq!(
            sum,
            i128::from(amount),
            "round {round}: {amount} by {weights:?}"
        );
        let total: i128 = weights.iter().sum();
        for (p, w) in parts.iter().zip(&weights) {
            if *w == 0 {
                assert_eq!(*p, 0, "a zero weight got money");
            }
            assert!(amount >= 0 || *p <= 0, "a part has the wrong sign");
            assert!(amount <= 0 || *p >= 0, "a part has the wrong sign");
            // Each part is its exact share rounded down or up.
            let exact = i128::from(amount).abs() * w;
            let diff = (i128::from(*p).abs() * total - exact).abs();
            assert!(diff < total, "round {round}: part {p} is not its share");
        }
    }
}

#[test]
fn allocation_examples() {
    assert_eq!(allocate(100, &[1, 1, 1]), Ok(vec![34, 33, 33]));
    assert_eq!(allocate(-100, &[1, 1, 1]), Ok(vec![-34, -33, -33]));
    assert_eq!(allocate(5, &[0, 1, 1]), Ok(vec![0, 3, 2]));
    assert_eq!(allocate(1000, &[70, 30]), Ok(vec![700, 300]));
    assert_eq!(allocate(1, &[1, 1]), Ok(vec![1, 0]));
    assert_eq!(allocate(2, &[2, 1, 1]), Ok(vec![1, 1, 0]));
    assert_eq!(allocate(0, &[1, 2]), Ok(vec![0, 0]));
    assert_eq!(
        allocate(i64::MIN, &[1, 1]),
        Ok(vec![i64::MIN / 2, i64::MIN / 2])
    );
    assert_eq!(
        allocate(i64::MAX, &[1, 1]),
        Ok(vec![i64::MAX / 2 + 1, i64::MAX / 2])
    );
    assert!(allocate(10, &[0, 0]).is_err());
    assert!(allocate(10, &[1, -1]).is_err());
}

#[test]
fn formats_by_locale() {
    let f = |amount: i64, code: &str, tag: &str| {
        format(
            amount,
            code,
            minor_digits(code).unwrap(),
            locale(tag).unwrap(),
            Display::Symbol,
        )
    };
    assert_eq!(f(123_456, "BRL", "pt-BR"), "R$ 1.234,56");
    assert_eq!(f(-123_456, "BRL", "pt-BR"), "-R$ 1.234,56");
    assert_eq!(f(123_456, "USD", "en-US"), "$1,234.56");
    assert_eq!(f(-5, "USD", "en-US"), "-$0.05");
    assert_eq!(f(123_456, "USD", "pt-BR"), "US$ 1.234,56");
    assert_eq!(f(123_456, "EUR", "de-DE"), "1.234,56 €");
    assert_eq!(f(123_456, "EUR", "fr-FR"), "1 234,56 €");
    assert_eq!(f(123_456_789, "EUR", "es-ES"), "1.234.567,89 €");
    assert_eq!(f(1235, "JPY", "ja-JP"), "¥1,235");
    assert_eq!(f(1_234_567, "KWD", "en-US"), "KWD1,234.567");
    assert_eq!(f(0, "BRL", "pt-BR"), "R$ 0,00");
    assert_eq!(f(i64::MIN, "BRL", "pt-BR"), "-R$ 92.233.720.368.547.758,08");
    assert_eq!(f(i64::MAX, "USD", "en-US"), "$92,233,720,368,547,758.07");
    assert_eq!(format(-990, "BRL", 2, br(), Display::Code), "-BRL 9,90");
    assert_eq!(format(-990, "BRL", 2, br(), Display::None), "-9,90");
}

fn p(text: &str, code: &str, tag: Option<&str>) -> Result<i64, MoneyError> {
    parse(
        text,
        code,
        minor_digits(code).unwrap(),
        tag.and_then(locale),
    )
}

#[test]
fn parses_written_amounts() {
    let cases: &[(&str, &str, Option<&str>, i64)] = &[
        ("R$ 1.234,56", "BRL", None, 123_456),
        ("R$ 1.234,56", "BRL", Some("pt-BR"), 123_456),
        ("1234.56", "USD", None, 123_456),
        ("1,234.56", "USD", Some("en-US"), 123_456),
        ("$1,234.56", "USD", None, 123_456),
        ("-R$ 10,00", "BRL", None, -1000),
        ("R$ -10,00", "BRL", None, -1000),
        ("(10.00)", "USD", None, -1000),
        ("10,00-", "BRL", None, -1000),
        ("\u{2212}3,5", "BRL", None, -350),
        ("1.234,5 €", "EUR", None, 123_450),
        ("1 234,56 €", "EUR", Some("fr-FR"), 123_456),
        ("1\u{202f}234,56\u{a0}€", "EUR", Some("fr-FR"), 123_456),
        ("BRL 7", "BRL", None, 700),
        ("1.500", "BRL", Some("en-US"), 150),
        ("1.234.567", "BRL", None, 123_456_700),
        ("1.234", "BRL", Some("pt-BR"), 123_400),
        ("¥1,235", "JPY", Some("ja-JP"), 1235),
        ("1,0", "JPY", None, 1),
        ("+0,01", "BRL", None, 1),
        ("92233720368547758.07", "USD", None, i64::MAX),
        ("-92233720368547758.08", "USD", None, i64::MIN),
    ];
    for (text, code, tag, want) in cases {
        assert_eq!(p(text, code, *tag), Ok(*want), "{text:?} {tag:?}");
    }
    for big in ["92233720368547758.08", &"9".repeat(60)] {
        assert_eq!(p(big, "USD", None), Err(MoneyError::Overflow), "{big}");
    }
}

#[test]
fn refuses_what_is_not_an_amount() {
    let bad = [
        "",
        "R$",
        "abc",
        "1.234",
        "1,234",
        "1,2,3.4.5",
        "12,34.5.6",
        "1.2345",
        "10,001",
        "1..2",
        "1.",
        "US$ 10",
        "$ 10",
        "--1",
        "1 2",
        "1.23.456,00",
        "12-3",
        "(-1)",
        "0x10",
        "1e3",
        "R$ R$ 1",
        "1,0000,00",
    ];
    for text in bad {
        let got = p(text, "BRL", None);
        assert!(
            matches!(got, Err(MoneyError::Invalid(_))),
            "{text:?} parsed as {got:?}"
        );
    }
    let in_locale = [("1,234.56", "BRL", "pt-BR"), ("1.234,56", "USD", "en-US")];
    for (text, code, tag) in in_locale {
        assert!(p(text, code, Some(tag)).is_err(), "{text} in {tag}");
    }
    assert!(p("1,5", "JPY", None).is_err());
}

#[test]
fn format_then_parse_is_the_same_amount() {
    let mut g = Gen(7);
    for _ in 0..5_000 {
        let amount = g.amount();
        for tag in LOCALES {
            let loc = locale(tag).unwrap();
            for code in ["BRL", "USD", "EUR", "JPY", "KWD"] {
                let places = minor_digits(code).unwrap();
                let text = format(amount, code, places, loc, Display::Symbol);
                assert_eq!(
                    parse(&text, code, places, Some(loc)),
                    Ok(amount),
                    "{text} in {tag}"
                );
            }
        }
    }
}

#[test]
fn decimals_are_read_exactly() {
    assert_eq!(decimal("5.4321"), Ok((54_321, 4)));
    assert_eq!(decimal("100"), Ok((100, 0)));
    assert_eq!(decimal("0.000000000000000001"), Ok((1, 18)));
    for bad in [
        "",
        ".5",
        "5.",
        "-1",
        "1e5",
        "1.2.3",
        "0.0000000000000000001",
        "1,5",
    ] {
        assert!(decimal(bad).is_err(), "{bad}");
    }
}

#[test]
fn every_currency_is_iso_shaped_and_listed_once() {
    for (i, (code, digits)) in CURRENCIES.iter().enumerate() {
        assert!(code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase()));
        assert!(*digits <= 3);
        assert!(
            CURRENCIES.iter().skip(i + 1).all(|(c, _)| c != code),
            "{code}"
        );
    }
    assert_eq!(minor_digits("BRL"), Some(2));
    assert_eq!(minor_digits("JPY"), Some(0));
    assert_eq!(minor_digits("KWD"), Some(3));
    assert_eq!(minor_digits("XXX"), None);
    for tag in LOCALES {
        assert!(locale(tag).is_some(), "{tag}");
    }
}
