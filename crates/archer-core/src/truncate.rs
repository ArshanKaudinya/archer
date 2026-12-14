//! Cutting text to a budget of bytes without splitting a character.
//!
//! These cut raw text and escape nothing. Text for the terminal is cut by characters, after
//! escaping, by [`crate::escape::for_display_truncated`].

/// What marks text as cut short.
pub(crate) const CUT_MARK: char = '…';

/// The longest start of `text` of at most `max_bytes` bytes that ends on a character
/// boundary.
pub(crate) fn to_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// `text`, or when it is longer than `max_bytes`, its longest start that fits in `max_bytes`
/// with [`CUT_MARK`] after it. A budget too small for the mark keeps the cap and drops the
/// mark.
pub(crate) fn to_bytes_marked(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    match max_bytes.checked_sub(CUT_MARK.len_utf8()) {
        Some(room) => format!("{}{CUT_MARK}", to_bytes(text, room)),
        None => to_bytes(text, max_bytes).to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{CUT_MARK, to_bytes, to_bytes_marked};

    #[test]
    fn text_that_fits_exactly_is_kept_whole() {
        assert_eq!(to_bytes("abcd", 4), "abcd");
        assert_eq!(to_bytes_marked("abcd", 4), "abcd");
    }

    #[test]
    fn empty_text_stays_empty() {
        assert_eq!(to_bytes("", 0), "");
        assert_eq!(to_bytes_marked("", 0), "");
    }

    #[test]
    fn a_cut_never_splits_a_multibyte_character() {
        assert_eq!(to_bytes("aé", 2), "a");
        assert_eq!(to_bytes("aé", 3), "aé");
        assert_eq!(to_bytes("ééé", 5), "éé");
    }

    #[test]
    fn a_marked_cut_fits_the_mark_within_the_budget() {
        assert_eq!(to_bytes_marked("abcdef", 5), "ab…");
        assert_eq!(to_bytes_marked("abcdef", 5).len(), 5);
    }

    #[test]
    fn a_marked_cut_moves_back_to_a_character_boundary() {
        let cut = to_bytes_marked("éééé", 6);

        assert_eq!(cut, "é…");
        assert!(cut.len() <= 6);
    }

    #[test]
    fn a_budget_smaller_than_the_mark_keeps_the_cap_without_the_mark() {
        assert_eq!(to_bytes_marked("abcdef", CUT_MARK.len_utf8() - 1), "ab");
        assert_eq!(to_bytes_marked("abcdef", 0), "");
    }

    #[test]
    fn a_budget_exactly_the_mark_holds_only_the_mark() {
        assert_eq!(to_bytes_marked("abcdef", CUT_MARK.len_utf8()), "…");
    }
}
