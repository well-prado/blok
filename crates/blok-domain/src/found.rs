//! How well a text answers a word somebody typed in a search.

/// 0 when `word` is not in `text`, 1 when it is only inside or at the end of another word
/// ("place" in "replace"), 2 when a word of `text` starts with it. Both in lower case.
#[must_use]
pub fn found(text: &str, word: &str) -> usize {
    let mut best = 0;
    for (at, _) in text.match_indices(word) {
        let before = text[..at].chars().next_back();
        if before.is_none_or(|c| !c.is_alphanumeric()) {
            return 2;
        }
        best = 1;
    }
    best
}

/// What a field `worth` so much gives a word: the start of a word before the inside of one, and
/// either in a better field before both in a lesser one. `None` when it does not have it.
#[must_use]
pub fn worth(field: usize, text: &str, word: &str) -> Option<usize> {
    match found(text, word) {
        0 => None,
        how => Some(field * 2 + how - 2),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_word_counts_more_than_the_inside_of_another() {
        assert_eq!(found("google-docs/replace-text@1", "place"), 1);
        assert_eq!(found("open-meteo/search-place@1", "place"), 2);
        assert_eq!(found("replaces a place", "place"), 2);
        assert_eq!(found("resend/send-email", "mail"), 1);
        assert_eq!(found("ação", "ção"), 1);
        assert_eq!(found("slack", "place"), 0);
        assert_eq!(worth(3, "search-place", "place"), Some(6));
        assert_eq!(worth(3, "replace-text", "place"), Some(5));
        assert_eq!(worth(2, "place", "place"), Some(4));
        assert_eq!(worth(1, "slack", "place"), None);
    }
}
