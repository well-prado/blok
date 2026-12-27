//! How well a thing answers the words somebody typed.

use blok_domain::worth;

/// In lower case, with "e-mail" and "email" as one word.
fn plain(text: &str) -> String {
    text.to_lowercase().replace("e-mail", "email")
}

/// The words of a query, in lower case.
pub(super) fn words(q: Option<&str>) -> Vec<String> {
    let q = plain(q.unwrap_or_default());
    q.split_whitespace().map(str::to_owned).collect()
}

/// `None` unless every word is in one of `fields`; a word counts what the best field that has it
/// is worth, and the start of a word more than the inside of one ("place" in "replace").
pub(super) fn score(words: &[String], fields: &[(usize, &str)]) -> Option<usize> {
    let fields: Vec<_> = fields.iter().map(|(n, f)| (*n, plain(f))).collect();
    words.iter().try_fold(0, |total, word| {
        let has = fields
            .iter()
            .filter_map(|(n, field)| worth(*n, field, word));
        Some(total + has.max()?)
    })
}

/// What answers best first, equals in the order they came: a page of `most`, and how many there
/// are.
pub(super) fn best<T>(mut hits: Vec<(usize, T)>, most: usize) -> (Vec<T>, usize) {
    hits.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    let total = hits.len();
    (
        hits.into_iter().take(most).map(|(_, hit)| hit).collect(),
        total,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn every_word_must_be_found_and_the_name_counts_most() {
        let of = |q| {
            score(
                &words(Some(q)),
                &[(3, "orders/Create"), (1, "Makes an order")],
            )
        };
        assert_eq!(of("ORDER"), Some(6));
        assert_eq!(of("order makes"), Some(8));
        assert_eq!(of("order pay"), None);
        assert_eq!(of(" "), Some(0));
        let mail = |q| {
            score(
                &words(Some(q)),
                &[(3, "mail/Send email"), (1, "Sends an E-mail")],
            )
        };
        assert_eq!((mail("e-mail"), mail("email")), (Some(6), Some(6)));
        let (page, total) = best(vec![(1, "a"), (3, "b"), (3, "c")], 2);
        assert_eq!((page, total), (vec!["b", "c"], 3));
    }
}
