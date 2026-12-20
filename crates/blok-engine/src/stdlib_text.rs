//! Text helpers the standard text nodes share: accent folding (`text/slug@1`,
//! `text/normalize@1`).

use unicode_normalization::UnicodeNormalization as _;
use unicode_normalization::char::is_combining_mark;

/// The ASCII form of a lower case Latin letter with a mark.
pub(crate) fn fold(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'ç' | 'ć' | 'č' | 'ĉ' => "c",
        'ď' | 'đ' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => "e",
        'ğ' => "g",
        'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' | 'ı' => "i",
        'ł' | 'ľ' => "l",
        'ñ' | 'ń' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => "o",
        'ř' => "r",
        'ś' | 'š' | 'ş' | 'ș' => "s",
        'ť' | 'ț' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' | 'ų' => "u",
        'ý' | 'ÿ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        'ß' => "ss",
        'æ' => "ae",
        'œ' => "oe",
        'þ' => "th",
        _ => return None,
    })
}

/// `text` with its accents removed: a Latin letter of the table [`fold`] knows becomes its ASCII
/// form, any other letter loses its combining marks (`ǎ` gives `a`, `й` gives `и`); letters
/// without marks (`ж`, `中`) stay. Upper case letters keep their case (`É` gives `E`).
pub(crate) fn fold_accents(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let lower = c.to_lowercase().next().unwrap_or(c);
        if let Some(ascii) = fold(lower) {
            if c == lower {
                out.push_str(ascii);
            } else {
                out.push_str(&ascii.to_uppercase());
            }
        } else if c.is_ascii() {
            out.push(c);
        } else {
            out.extend(std::iter::once(c).nfd().filter(|m| !is_combining_mark(*m)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accents_fold() {
        assert_eq!(
            fold_accents("Ação É ŁÓDŹ ǎ й straße"),
            "Acao E LODZ a и strasse"
        );
        assert_eq!(fold_accents("中文 ж"), "中文 ж");
    }
}
