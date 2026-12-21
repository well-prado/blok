//! The JSON Schema `"format"` values the validator checks (BLOK-198): `email`, `uuid`, `date`,
//! `date-time`, `time` and `uri`. Any other format is an annotation, as JSON Schema allows.

/// Why `value` is not the `format`, or None when it is (or the format is not one we check).
pub fn problem(format: &str, value: &str) -> Option<&'static str> {
    let ok = match format {
        "email" => email(value).is_ok(),
        "uuid" => uuid(value),
        "date" => chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok() && value.len() == 10,
        "date-time" => chrono::DateTime::parse_from_rfc3339(value).is_ok(),
        "time" => {
            chrono::NaiveTime::parse_from_str(value.trim_end_matches('Z'), "%H:%M:%S%.f").is_ok()
        }
        "uri" => uri(value),
        _ => return None,
    };
    (!ok).then_some(match format {
        "email" => "must be an email address",
        "uuid" => "must be a UUID",
        "date" => "must be a date (YYYY-MM-DD)",
        "date-time" => "must be an RFC 3339 date-time",
        "time" => "must be a time (HH:MM:SS)",
        _ => "must be an absolute URI",
    })
}

/// The domain of an email address, or why it is not one (the rule `validate/email@1` applies).
pub fn email(email: &str) -> Result<&str, &'static str> {
    if email.is_empty() {
        return Err("empty");
    }
    if email.len() > 254 {
        return Err("too_long");
    }
    let (local, domain) = email.rsplit_once('@').ok_or("no_at")?;
    let local_char = |c: char| c.is_ascii_alphanumeric() || "!#$%&'*+/=?^_`{|}~.-".contains(c);
    if local.is_empty()
        || local.len() > 64
        || !local.chars().all(local_char)
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
    {
        return Err("local_part");
    }
    let labels: Vec<&str> = domain.split('.').collect();
    let label_ok = |l: &&str| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    let tld_ok = labels
        .last()
        .is_some_and(|t| t.len() >= 2 && t.chars().all(|c| c.is_ascii_alphabetic()));
    if labels.len() < 2 || !labels.iter().all(label_ok) || !tld_ok {
        return Err("domain");
    }
    Ok(domain)
}

fn uuid(value: &str) -> bool {
    let groups: Vec<&str> = value.split('-').collect();
    groups.len() == 5
        && groups.iter().map(|g| g.len()).eq([8, 4, 4, 4, 12])
        && groups
            .iter()
            .all(|g| g.chars().all(|c| c.is_ascii_hexdigit()))
}

fn uri(value: &str) -> bool {
    let Some((scheme, rest)) = value.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))
        && !rest.is_empty()
        && !value.chars().any(char::is_whitespace)
}

#[cfg(test)]
mod tests {
    use super::problem;

    #[test]
    fn checks_the_formats_it_knows_and_ignores_the_rest() {
        assert_eq!(problem("email", "ana@example.com"), None);
        assert_eq!(problem("email", "ana"), Some("must be an email address"));
        assert_eq!(
            problem("uuid", "0190c6e4-8a2b-7c3d-9e4f-0a1b2c3d4e5f"),
            None
        );
        assert!(problem("uuid", "0190c6e4").is_some());
        assert_eq!(problem("date", "2026-12-21"), None);
        assert!(problem("date", "2026-13-01").is_some());
        assert_eq!(problem("date-time", "2026-12-21T04:00:00Z"), None);
        assert!(problem("date-time", "2026-12-21").is_some());
        assert_eq!(problem("time", "04:00:00"), None);
        assert_eq!(problem("uri", "https://example.com/x"), None);
        assert!(problem("uri", "example.com").is_some());
        assert_eq!(problem("png", "anything"), None);
    }
}
