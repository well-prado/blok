//! Label sets, their fingerprint and the label-name rule (Prometheus' `[a-zA-Z_][a-zA-Z0-9_]*`).

use std::collections::BTreeMap;

/// A label set, sorted by name so its fingerprint and its JSON never depend on insertion order.
pub type Labels = BTreeMap<String, String>;

/// The label every alert carries with its rule's name.
pub const ALERTNAME: &str = "alertname";
/// The metric-name label a query's sample may carry; an alert drops it, as Prometheus does.
pub const METRIC_NAME: &str = "__name__";

/// A stable 64-bit FNV-1a hash of the label set, in hex: the alert's identity within its rule.
pub fn fingerprint(labels: &Labels) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut hash = OFFSET;
    for (name, value) in labels {
        for byte in name
            .bytes()
            .chain(std::iter::once(0xff))
            .chain(value.bytes())
            .chain(std::iter::once(0xff))
        {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(PRIME);
        }
    }
    format!("{hash:016x}")
}

/// Whether `name` is a valid label name.
pub fn valid_label_name(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}
