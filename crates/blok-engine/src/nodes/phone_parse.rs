//! `phone/parse@1`: a phone number as written by a person, read into E.164 (`+5511987654321`).
//!
//! Scope. Brazilian numbers are checked in full: the area code (DDD) must be one Anatel assigns,
//! a mobile has 9 digits starting with 9, a landline 8 starting with 2 to 5; a national number
//! may carry the trunk `0` and a carrier code (`0 21 11 98765-4321`), and the node gives the
//! type and the national format `(11) 98765-4321`. Other countries are read by their calling
//! code (`+351 912 345 678`, or `defaultCountry` for a number without one): the node checks
//! how many digits a number of that country has where that is fixed ([`digits_of`]), else only
//! E.164's length (6 to 15 digits with the code), and gives `type` `unknown`; it does not know
//! the rest of their numbering plans. Special numbers (0800, 4004, 190) are not valid phones here.
//! A text that is not a number gives `valid: false`, not an error.

use std::sync::Arc;

use blok_domain::{BlokError, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::ports::NodeHandler;
use crate::stdlib::{Call, contract as parse, node, opt_text, text};

pub const ID: &str = "phone/parse@1";

/// Input `{phone, defaultCountry?}`; output `{valid, e164, country, countryCode, nationalNumber,
/// areaCode, type, formatted}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Reads a phone number into E.164 (default country BR), with its type (mobile or landline) and whether it is valid. Outside Brazil valid says only that its length is right.",
            "input": { "type": "object", "additionalProperties": false, "required": ["phone"],
                "properties": {
                    "phone": { "type": "string", "maxLength": 64 },
                    "defaultCountry": { "type": "string", "pattern": "^[A-Za-z]{2}$", "default": "BR",
                        "description": "ISO 3166 code of the country of a number written without +code." }
                } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["valid", "e164", "country", "countryCode", "nationalNumber", "areaCode", "type", "formatted"],
                "properties": {
                    "valid": { "type": "boolean" },
                    "e164": { "type": "string", "description": "+ and digits; empty when not valid." },
                    "country": { "type": "string", "description": "ISO 3166 code; empty when the calling code is shared (+1, +7) or unknown." },
                    "countryCode": { "type": "string", "description": "Calling code digits (55)." },
                    "nationalNumber": { "type": "string" },
                    "areaCode": { "type": "string", "description": "The DDD of a Brazilian number; empty elsewhere." },
                    "type": { "type": "string", "enum": ["mobile", "landline", "unknown"] },
                    "formatted": { "type": "string", "description": "(11) 98765-4321 in Brazil, +code number elsewhere." }
                } },
            "errors": ["unknown_country"],
            "errorMeanings": { "unknown_country": "defaultCountry is not a country this node knows the calling code of." }
        }),
    )
}

#[allow(clippy::unnecessary_wraps)] // every system node's handler has this signature (build.rs)
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(node(contract(), run, &deps.clock))
}

/// A number read: calling code and national digits.
struct Read {
    code: &'static str,
    national: String,
}

fn run(input: &Value, call: &Call<'_>) -> Result<Value, BlokError> {
    let country = opt_text(input, "defaultCountry")
        .unwrap_or("BR")
        .to_ascii_uppercase();
    let Some(default_code) = code_of(&country) else {
        let why = format!("\"{country}\" is not a country this node knows.");
        return Err(call.fail("unknown_country", why));
    };
    let parsed = read(text(input, "phone"), default_code);
    Ok(match parsed {
        Some(r) if r.code == "55" => brazil(&r.national).unwrap_or_else(invalid),
        Some(r) => other(&r, &country).unwrap_or_else(invalid),
        None => invalid(),
    })
}

fn invalid() -> Value {
    json!({ "valid": false, "e164": "", "country": "", "countryCode": "", "nationalNumber": "",
        "areaCode": "", "type": "unknown", "formatted": "" })
}

/// The calling code and national digits of `phone`: after `+` or `00` the code is read from
/// the number, else it is `default_code` (a Brazilian number written with 55 but no `+` is
/// also read). `None` when it holds anything but digits and the usual separators.
fn read(phone: &str, default_code: &'static str) -> Option<Read> {
    let phone = phone.trim();
    let (plus, rest) = match phone.strip_prefix('+') {
        Some(rest) => (true, rest),
        None => (false, phone),
    };
    let mut digits = String::with_capacity(rest.len());
    for c in rest.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
        } else if !matches!(c, ' ' | '-' | '.' | '(' | ')' | '/') {
            return None;
        }
    }
    let international = if plus {
        Some(digits.as_str())
    } else {
        digits.strip_prefix("00").filter(|d| !d.starts_with('0'))
    };
    if let Some(intl) = international {
        let code = (1..=3).find_map(|n| intl.get(..n).and_then(known_code))?;
        return Some(Read {
            code,
            national: intl[code.len()..].to_owned(),
        });
    }
    if default_code == "55" && matches!(digits.len(), 12 | 13) && digits.starts_with("55") {
        return Some(Read {
            code: "55",
            national: digits[2..].to_owned(),
        });
    }
    Some(Read {
        code: default_code,
        national: digits,
    })
}

/// Anatel's area codes (DDD).
const DDD: [u8; 67] = [
    11, 12, 13, 14, 15, 16, 17, 18, 19, 21, 22, 24, 27, 28, 31, 32, 33, 34, 35, 37, 38, 41, 42, 43,
    44, 45, 46, 47, 48, 49, 51, 53, 54, 55, 61, 62, 63, 64, 65, 66, 67, 68, 69, 71, 73, 74, 75, 77,
    79, 81, 82, 83, 84, 85, 86, 87, 88, 89, 91, 92, 93, 94, 95, 96, 97, 98, 99,
];

/// A Brazilian national number (trunk `0` and carrier code allowed) checked and formatted.
fn brazil(national: &str) -> Option<Value> {
    let n = match (national.strip_prefix('0'), national.len()) {
        (Some(_), 13 | 14) => &national[3..],
        (Some(rest), 11 | 12) => rest,
        _ => national,
    };
    let ddd: u8 = n.get(..2)?.parse().ok()?;
    let number = &n[2..];
    let first = number.bytes().next()?;
    let kind = match (number.len(), first) {
        (9, b'9') => "mobile",
        (8, b'2'..=b'5') => "landline",
        _ => return None,
    };
    if !DDD.contains(&ddd) {
        return None;
    }
    let split = number.len() - 4;
    Some(json!({
        "valid": true, "e164": format!("+55{n}"), "country": "BR", "countryCode": "55",
        "nationalNumber": n, "areaCode": &n[..2], "type": kind,
        "formatted": format!("({ddd}) {}-{}", &number[..split], &number[split..]),
    }))
}

/// The fewest and most national digits a person's number has in the countries of `code`, for the
/// ones where that is fixed; the rest have E.164's own length alone.
fn digits_of(code: &str) -> (usize, usize) {
    match code {
        "1" | "7" | "30" | "57" | "90" | "91" => (10, 10),
        "27" | "34" | "41" | "48" | "56" | "61" | "351" => (9, 9),
        "33" => (9, 13), // A French machine's number is longer.
        "31" => (9, 11), // As a Dutch one's.
        "44" => (9, 10),
        "45" | "852" => (8, 8),
        "52" | "54" => (10, 11), // The old mobile `1` of Mexico, the `9` of Argentina.
        _ => (4, 15),
    }
}

/// Whether a national number of the +1 countries is written as their plan has it: neither the
/// area nor the exchange starts with 0 or 1.
fn north_american(national: &str) -> bool {
    let digits = national.as_bytes();
    [0, 3]
        .iter()
        .all(|at| digits.get(*at).is_some_and(|d| *d >= b'2'))
}

/// A number of another country, checked by its length.
fn other(read: &Read, default_country: &str) -> Option<Value> {
    let keeps_zero = read.code == "39"; // Italy keeps the leading 0 of its numbers.
    // What is dialed before a number inside its country: 0 in most. A Russian number may itself
    // start with the 8, so it is one only before a whole number.
    let trunk = match read.code {
        "1" => '1',
        "7" if read.national.len() == 11 => '8',
        _ => '0',
    };
    let national = if keeps_zero {
        read.national.as_str()
    } else {
        read.national.strip_prefix(trunk).unwrap_or(&read.national)
    };
    let total = read.code.len() + national.len();
    let (fewest, most) = digits_of(read.code);
    if !(6..=15).contains(&total) || !(fewest..=most).contains(&national.len()) {
        return None;
    }
    if read.code == "1" && !north_american(national) {
        return None;
    }
    let country = if code_of(default_country) == Some(read.code) {
        default_country.to_owned()
    } else {
        country_of(read.code).unwrap_or_default().to_owned()
    };
    Some(json!({
        "valid": true, "e164": format!("+{}{national}", read.code), "country": country,
        "countryCode": read.code, "nationalNumber": national, "areaCode": "", "type": "unknown",
        "formatted": format!("+{} {national}", read.code),
    }))
}

/// The calling code of ISO country `iso`.
fn code_of(iso: &str) -> Option<&'static str> {
    COUNTRIES
        .iter()
        .find(|(c, _)| *c == iso)
        .map(|(_, code)| *code)
}

/// The calling code `prefix` when one is assigned to a country.
fn known_code(prefix: &str) -> Option<&'static str> {
    COUNTRIES
        .iter()
        .find(|(_, code)| *code == prefix)
        .map(|(_, code)| *code)
}

/// The only country of calling code `code`, `None` when it is shared or unknown.
fn country_of(code: &str) -> Option<&'static str> {
    let mut found = COUNTRIES.iter().filter(|(_, c)| *c == code);
    let first = found.next()?;
    found.next().is_none().then_some(first.0)
}

/// ISO 3166 code and calling code of the countries this node knows (ITU-T E.164 assignments;
/// NANP and +7 members beyond the main ones are left out).
const COUNTRIES: &[(&str, &str)] = &[
    ("US", "1"),
    ("CA", "1"),
    ("RU", "7"),
    ("KZ", "7"),
    ("EG", "20"),
    ("ZA", "27"),
    ("GR", "30"),
    ("NL", "31"),
    ("BE", "32"),
    ("FR", "33"),
    ("ES", "34"),
    ("HU", "36"),
    ("IT", "39"),
    ("RO", "40"),
    ("CH", "41"),
    ("AT", "43"),
    ("GB", "44"),
    ("DK", "45"),
    ("SE", "46"),
    ("NO", "47"),
    ("PL", "48"),
    ("DE", "49"),
    ("PE", "51"),
    ("MX", "52"),
    ("CU", "53"),
    ("AR", "54"),
    ("BR", "55"),
    ("CL", "56"),
    ("CO", "57"),
    ("VE", "58"),
    ("MY", "60"),
    ("AU", "61"),
    ("ID", "62"),
    ("PH", "63"),
    ("NZ", "64"),
    ("SG", "65"),
    ("TH", "66"),
    ("JP", "81"),
    ("KR", "82"),
    ("VN", "84"),
    ("CN", "86"),
    ("TR", "90"),
    ("IN", "91"),
    ("PK", "92"),
    ("AF", "93"),
    ("LK", "94"),
    ("MM", "95"),
    ("IR", "98"),
    ("SS", "211"),
    ("MA", "212"),
    ("DZ", "213"),
    ("TN", "216"),
    ("LY", "218"),
    ("GM", "220"),
    ("SN", "221"),
    ("MR", "222"),
    ("ML", "223"),
    ("GN", "224"),
    ("CI", "225"),
    ("BF", "226"),
    ("NE", "227"),
    ("TG", "228"),
    ("BJ", "229"),
    ("MU", "230"),
    ("LR", "231"),
    ("SL", "232"),
    ("GH", "233"),
    ("NG", "234"),
    ("TD", "235"),
    ("CF", "236"),
    ("CM", "237"),
    ("CV", "238"),
    ("ST", "239"),
    ("GQ", "240"),
    ("GA", "241"),
    ("CG", "242"),
    ("CD", "243"),
    ("AO", "244"),
    ("GW", "245"),
    ("SC", "248"),
    ("SD", "249"),
    ("RW", "250"),
    ("ET", "251"),
    ("SO", "252"),
    ("DJ", "253"),
    ("KE", "254"),
    ("TZ", "255"),
    ("UG", "256"),
    ("BI", "257"),
    ("MZ", "258"),
    ("ZM", "260"),
    ("MG", "261"),
    ("RE", "262"),
    ("ZW", "263"),
    ("NA", "264"),
    ("MW", "265"),
    ("LS", "266"),
    ("BW", "267"),
    ("SZ", "268"),
    ("KM", "269"),
    ("ER", "291"),
    ("AW", "297"),
    ("FO", "298"),
    ("GL", "299"),
    ("GI", "350"),
    ("PT", "351"),
    ("LU", "352"),
    ("IE", "353"),
    ("IS", "354"),
    ("AL", "355"),
    ("MT", "356"),
    ("CY", "357"),
    ("FI", "358"),
    ("BG", "359"),
    ("LT", "370"),
    ("LV", "371"),
    ("EE", "372"),
    ("MD", "373"),
    ("AM", "374"),
    ("BY", "375"),
    ("AD", "376"),
    ("MC", "377"),
    ("SM", "378"),
    ("UA", "380"),
    ("RS", "381"),
    ("ME", "382"),
    ("XK", "383"),
    ("HR", "385"),
    ("SI", "386"),
    ("BA", "387"),
    ("MK", "389"),
    ("CZ", "420"),
    ("SK", "421"),
    ("LI", "423"),
    ("FK", "500"),
    ("BZ", "501"),
    ("GT", "502"),
    ("SV", "503"),
    ("HN", "504"),
    ("NI", "505"),
    ("CR", "506"),
    ("PA", "507"),
    ("HT", "509"),
    ("GP", "590"),
    ("BO", "591"),
    ("GY", "592"),
    ("EC", "593"),
    ("GF", "594"),
    ("PY", "595"),
    ("MQ", "596"),
    ("SR", "597"),
    ("UY", "598"),
    ("CW", "599"),
    ("TL", "670"),
    ("BN", "673"),
    ("PG", "675"),
    ("TO", "676"),
    ("SB", "677"),
    ("VU", "678"),
    ("FJ", "679"),
    ("WS", "685"),
    ("NC", "687"),
    ("PF", "689"),
    ("KP", "850"),
    ("HK", "852"),
    ("MO", "853"),
    ("KH", "855"),
    ("LA", "856"),
    ("BD", "880"),
    ("TW", "886"),
    ("MV", "960"),
    ("LB", "961"),
    ("JO", "962"),
    ("SY", "963"),
    ("IQ", "964"),
    ("KW", "965"),
    ("SA", "966"),
    ("YE", "967"),
    ("OM", "968"),
    ("PS", "970"),
    ("AE", "971"),
    ("IL", "972"),
    ("BH", "973"),
    ("QA", "974"),
    ("BT", "975"),
    ("MN", "976"),
    ("NP", "977"),
    ("TJ", "992"),
    ("TM", "993"),
    ("AZ", "994"),
    ("GE", "995"),
    ("KG", "996"),
    ("UZ", "998"),
];
